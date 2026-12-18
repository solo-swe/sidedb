//! The schema's expressions: CEL, for the fields and events sidedb derives wherever it opens a database (ADR-005), and
//! the rules that settle a concurrent write (ADR-006), and aggregates' parts (ADR-008). Setting a schema checks each one
//! ([`Expression::check`], [`Expression::check_resolve`], [`Expression::check_part`]); every store
//! compiles them with the same limits, so none takes more than its share of the stack, and each evaluation is held to
//! [`MAX_ITERATIONS`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock};

use cel::common::ast::{
    CallExpr, ComprehensionExpr, EntryExpr, Expr, LiteralValue, MapExpr, StructExpr, operators,
};
use cel::objects::{Key, Map};
use cel::{Context, Env, ExecutionError, IdedExpr, RuntimeOptions, Value as Cel};

use crate::schema::Combination;
use crate::{
    Author, DerivedData, Event, EventRule, Item, Kind, KindSchema, Neighbor, Scalar, Value,
};

/// The most bytes an expression may have.
pub(crate) const MAX_SOURCE_BYTES: usize = 4096;
/// How deep brackets may nest: cel's parser recurses for each, before its own depth check counts them.
pub(crate) const MAX_BRACKETS: usize = 8;
/// How deep cel's parser may go: operators chained, members selected.
const MAX_PARSE_DEPTH: u16 = 32;
/// How many steps `filter`, `map`, `exists` and `all` may take in one evaluation, all of them together.
pub(crate) const MAX_ITERATIONS: u64 = 100_000;
/// How deep a value given to an expression may nest; one past it reads as null.
const MAX_VALUE_DEPTH: usize = 16;

/// What evaluates them, in the index's signature: another engine may derive otherwise, so the index is rebuilt.
pub(crate) const ENGINE: &str = "cel 0.16.1";

/// CEL's standard functions and macros, with the iteration budget. No clock, no randomness: every replica derives the
/// same.
static ENV: LazyLock<Arc<Env>> = LazyLock::new(|| {
    let mut env = Env::stdlib();
    env.set_options(RuntimeOptions::default().with_max_iterations(MAX_ITERATIONS));
    Arc::new(env)
});

/// A compiled expression.
#[derive(Debug, Clone)]
pub(crate) struct Expression(Arc<IdedExpr>);

impl Expression {
    /// Compiles `source` within the limits; why not, when it can't be.
    pub(crate) fn compile(source: &str) -> Result<Self, String> {
        if source.len() > MAX_SOURCE_BYTES {
            return Err(format!("an expression is at most {MAX_SOURCE_BYTES} bytes"));
        }
        if bracket_depth(source) > MAX_BRACKETS {
            return Err(format!(
                "brackets nest at most {MAX_BRACKETS} deep in an expression"
            ));
        }
        ENV.parser()
            .max_recursion_depth(MAX_PARSE_DEPTH)
            .parse(source)
            .map(|expr| Self(Arc::new(expr)))
            .map_err(|errors| {
                let message = errors.to_string();
                message.lines().next().unwrap_or(&message).to_owned()
            })
    }

    /// Compiles `source`, and refuses a function CEL's standard library doesn't have, wherever it's called, and a name
    /// it reads that is neither `item`, `neighbors` nor CEL's: found by evaluating it for an item with no fields and no
    /// neighbors.
    pub(crate) fn check(source: &str) -> Result<(), String> {
        Self::check_against(
            source,
            &Input::blank(),
            "an expression reads item and neighbors",
        )
    }

    /// As [`Expression::check`], for a rule that settles a concurrent write (ADR-006): it reads `item` and `values`.
    pub(crate) fn check_resolve(source: &str) -> Result<(), String> {
        let input = Input::settling(Input::blank_item(), &[]);
        Self::check_against(source, &input, "a rule reads item and values")
    }

    /// As [`Expression::check`], for an aggregate's part (ADR-008): it reads `item`, the linking item, alone. One that
    /// names `neighbors` anywhere is refused, reached or not.
    pub(crate) fn check_part(source: &str) -> Result<(), String> {
        let reads = "an aggregate's expression reads item, the linking item, alone";
        let expression = Self::compile(source)?;
        if expression.reads_neighbors() {
            return Err(format!("neighbors isn't known: {reads}"));
        }
        Self::check_against(source, &Input::part(Input::blank_item()), reads)
    }

    /// Compiles `source`, and refuses a function CEL's standard library doesn't have and a name `input` doesn't have;
    /// `reads` says what it may read.
    fn check_against(source: &str, input: &Input, reads: &str) -> Result<(), String> {
        let expression = Self::compile(source)?;
        if let Some(name) = unknown_function(&expression.0) {
            return Err(format!(
                "{name}() isn't a function: an expression has CEL's standard functions"
            ));
        }
        match expression.eval(input) {
            Err(ExecutionError::UndeclaredReference(name)) => Err(format!(
                "{name} isn't known: {reads}, with CEL's standard functions"
            )),
            _ => Ok(()),
        }
    }

    fn eval(&self, input: &Input) -> Result<Cel, ExecutionError> {
        Cel::resolve(&self.0, &input.context)
    }

    /// Whether it may read `neighbors`: it names it anywhere, a comprehension's own variable of that name included.
    fn reads_neighbors(&self) -> bool {
        names(&self.0, "neighbors")
    }
}

/// What a kind's expressions read of the items one link away. A neighbor's links, ID, kind and whether it's deleted are
/// left out: a change to its links or its tombstone is always seen, and its ID and kind never change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NeighborReads {
    /// Every field, and when it was last written and by whom: an expression reads a neighbor in a way the analysis
    /// doesn't follow (compares it whole, iterates its fields, indexes them by a computed name).
    everything: bool,
    /// The fields read by name.
    fields: BTreeSet<String>,
    /// Whether `last_updated_at` or `last_updated_by` is read, which every write changes.
    stamps: bool,
}

impl NeighborReads {
    /// What `expressions` may read of a neighbor, together: an over-approximation, never less than they read.
    fn of<'a>(expressions: impl IntoIterator<Item = &'a Expression>) -> Self {
        let mut reads = Self::default();
        for expression in expressions {
            let _ = reads.shape(&expression.0, &Scope::default(), 0);
        }
        reads
    }

    /// Whether a neighbor whose `fields` changed, and its stamps when `stamps`, may derive differently for the kind.
    pub(crate) fn sees(&self, fields: &BTreeSet<String>, stamps: bool) -> bool {
        if self.everything {
            return stamps || !fields.is_empty();
        }
        (stamps && self.stamps) || !self.fields.is_disjoint(fields)
    }

    /// The shape of `expr`'s value, recording what it reads of a neighbor on the way; `everything` once it can't tell.
    fn shape(&mut self, expr: &IdedExpr, scope: &Scope, depth: usize) -> Shape {
        if self.everything || depth > MAX_SHAPE_DEPTH {
            self.everything = true;
            return Shape::Plain;
        }
        let depth = depth + 1;
        match &expr.expr {
            Expr::Ident(name) => scope.get(name),
            Expr::Literal(_) | Expr::Unspecified => Shape::Plain,
            Expr::Select(select) => {
                let operand = self.shape(&select.operand, scope, depth);
                self.member(&operand, &select.field)
            }
            Expr::List(list) => {
                let mut element = Shape::Plain;
                for e in &list.elements {
                    let shape = self.shape(e, scope, depth);
                    element = self.join(element, shape);
                }
                Shape::List(Box::new(element))
            }
            Expr::Map(MapExpr { entries }) | Expr::Struct(StructExpr { entries, .. }) => {
                for entry in entries {
                    let values = match &entry.expr {
                        EntryExpr::MapEntry(e) => vec![&e.key, &e.value],
                        EntryExpr::StructField(f) => vec![&f.value],
                    };
                    for value in values {
                        let shape = self.shape(value, scope, depth);
                        self.plain(&shape);
                    }
                }
                Shape::Plain
            }
            Expr::Call(call) => self.call(call, scope, depth),
            Expr::Comprehension(c) => self.comprehension(c, scope, depth),
        }
    }

    /// The shape of `operand`'s member `name`, recording a neighbor's field or stamp it reads.
    fn member(&mut self, operand: &Shape, name: &str) -> Shape {
        match operand {
            Shape::Neighbor if name == "item" => Shape::Item,
            Shape::Item if name == "fields" => Shape::Fields,
            Shape::Item if name == "last_updated_at" || name == "last_updated_by" => {
                self.stamps = true;
                Shape::Plain
            }
            Shape::Fields => {
                self.fields.insert(name.to_owned());
                Shape::Plain
            }
            _ => Shape::Plain,
        }
    }

    fn call(&mut self, call: &CallExpr, scope: &Scope, depth: usize) -> Shape {
        let mut args = Vec::new();
        for e in call.target.as_deref().into_iter().chain(&call.args) {
            args.push(self.shape(e, scope, depth));
        }
        let literal = |at: usize| match call.args.get(at).map(|e| &e.expr) {
            Some(Expr::Literal(LiteralValue::String(s))) => Some(s.inner().to_owned()),
            _ => None,
        };
        match (call.func_name.as_str(), args.as_slice()) {
            (operators::INDEX, [operand, key]) => {
                self.plain(key);
                match operand {
                    Shape::List(element) => (**element).clone(),
                    Shape::Plain => Shape::Plain,
                    _ => match literal(1) {
                        Some(name) => self.member(operand, &name),
                        None => self.whole(),
                    },
                }
            }
            (operators::CONDITIONAL, [condition, then, otherwise]) => {
                self.plain(condition);
                self.join(then.clone(), otherwise.clone())
            }
            (operators::ADD, [left, right])
                if [left, right]
                    .iter()
                    .all(|s| matches!(s, Shape::Plain | Shape::List(_))) =>
            {
                self.join(left.clone(), right.clone())
            }
            ("size", [Shape::Plain | Shape::List(_)]) => Shape::Plain,
            _ => {
                for arg in &args {
                    self.plain(arg);
                }
                Shape::Plain
            }
        }
    }

    fn comprehension(&mut self, c: &ComprehensionExpr, scope: &Scope, depth: usize) -> Shape {
        let range = self.shape(&c.iter_range, scope, depth);
        let mut inner = scope.clone();
        match (range, &c.iter_var2) {
            (Shape::List(element), None) => inner.set(&c.iter_var, *element),
            (Shape::List(element), Some(second)) => {
                inner.set(&c.iter_var, Shape::Plain);
                inner.set(second, *element);
            }
            (Shape::Plain, second) => {
                inner.set(&c.iter_var, Shape::Plain);
                if let Some(second) = second {
                    inner.set(second, Shape::Plain);
                }
            }
            // A neighbor, an item or its fields iterated: their keys, which the analysis doesn't follow
            _ => return self.whole(),
        }
        let mut accumulator = self.shape(&c.accu_init, scope, depth);
        for _ in 0..MAX_SHAPE_DEPTH {
            inner.set(&c.accu_var, accumulator.clone());
            let condition = self.shape(&c.loop_cond, &inner, depth);
            self.plain(&condition);
            let step = self.shape(&c.loop_step, &inner, depth);
            let next = self.join(accumulator.clone(), step);
            if next == accumulator {
                return self.shape(&c.result, &inner, depth);
            }
            accumulator = next;
        }
        self.whole()
    }

    /// Two shapes a value may have, as one: a plain value takes any shape, as selecting from one gives plain values.
    fn join(&mut self, a: Shape, b: Shape) -> Shape {
        match (a, b) {
            (Shape::Plain, s) | (s, Shape::Plain) => s,
            (Shape::List(a), Shape::List(b)) => Shape::List(Box::new(self.join(*a, *b))),
            (a, b) if a == b => a,
            _ => self.whole(),
        }
    }

    /// A value used whole (compared, converted, given to a function): when it holds a neighbor's data, it reads
    /// everything.
    fn plain(&mut self, shape: &Shape) {
        if *shape != Shape::Plain {
            self.whole();
        }
    }

    fn whole(&mut self) -> Shape {
        self.everything = true;
        Shape::Plain
    }
}

/// How deep the analysis follows an expression, and how many times it steps a comprehension: an expression is at most
/// [`MAX_PARSE_DEPTH`] deep, so only a pathological one reaches it, and it then reads everything.
const MAX_SHAPE_DEPTH: usize = 64;

/// What a value of an expression may hold of a neighbor: the analysis follows it through selections, indexes,
/// comprehensions, conditionals and list concatenation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    /// No neighbor's data, or only data already recorded as read.
    Plain,
    /// A list of values of the shape: `neighbors` is a list of neighbors.
    List(Box<Shape>),
    /// A neighbor: `edge` and `item`.
    Neighbor,
    /// A neighbor's item.
    Item,
    /// A neighbor's item's fields.
    Fields,
}

/// The shapes of the names in scope: `neighbors` at the top, and the variables of the comprehensions around.
#[derive(Debug, Clone, Default)]
struct Scope(HashMap<String, Shape>);

impl Scope {
    fn get(&self, name: &str) -> Shape {
        match self.0.get(name) {
            Some(shape) => shape.clone(),
            None if name == "neighbors" => Shape::List(Box::new(Shape::Neighbor)),
            None => Shape::Plain,
        }
    }

    fn set(&mut self, name: &str, shape: Shape) {
        self.0.insert(name.to_owned(), shape);
    }
}

/// Whether `expr`, or any expression within it, is the name `name`.
fn names(expr: &IdedExpr, name: &str) -> bool {
    match &expr.expr {
        Expr::Ident(ident) => ident == name,
        Expr::Call(call) => call
            .target
            .as_deref()
            .into_iter()
            .chain(&call.args)
            .any(|e| names(e, name)),
        Expr::Comprehension(c) => [
            &c.iter_range,
            &c.accu_init,
            &c.loop_cond,
            &c.loop_step,
            &c.result,
        ]
        .into_iter()
        .any(|e| names(e, name)),
        Expr::List(list) => list.elements.iter().any(|e| names(e, name)),
        Expr::Map(MapExpr { entries }) | Expr::Struct(StructExpr { entries, .. }) => {
            entries.iter().any(|entry| match &entry.expr {
                EntryExpr::MapEntry(e) => names(&e.key, name) || names(&e.value, name),
                EntryExpr::StructField(f) => names(&f.value, name),
            })
        }
        Expr::Select(select) => names(&select.operand, name),
        Expr::Literal(_) | Expr::Unspecified => false,
    }
}

/// The first function `expr` calls that the standard library doesn't have, by its name. An operator is a call too,
/// under a name that doesn't start with a letter (`_+_`, `@in`); a call on a qualified name (`optional.of`) may be a
/// function of that name.
fn unknown_function(expr: &IdedExpr) -> Option<String> {
    match &expr.expr {
        Expr::Call(call) => {
            let known = !call.func_name.starts_with(char::is_alphabetic)
                || ENV.function(&call.func_name).is_some()
                || call
                    .target
                    .as_deref()
                    .and_then(qualified_name)
                    .is_some_and(|q| ENV.function(&format!("{q}.{}", call.func_name)).is_some());
            if !known {
                return Some(call.func_name.clone());
            }
            call.target
                .as_deref()
                .into_iter()
                .chain(&call.args)
                .find_map(unknown_function)
        }
        Expr::Comprehension(c) => [
            &c.iter_range,
            &c.accu_init,
            &c.loop_cond,
            &c.loop_step,
            &c.result,
        ]
        .into_iter()
        .find_map(unknown_function),
        Expr::List(list) => list.elements.iter().find_map(unknown_function),
        Expr::Map(MapExpr { entries }) | Expr::Struct(StructExpr { entries, .. }) => {
            entries.iter().find_map(|entry| match &entry.expr {
                EntryExpr::MapEntry(e) => {
                    unknown_function(&e.key).or_else(|| unknown_function(&e.value))
                }
                EntryExpr::StructField(f) => unknown_function(&f.value),
            })
        }
        Expr::Select(select) => unknown_function(&select.operand),
        Expr::Ident(_) | Expr::Literal(_) | Expr::Unspecified => None,
    }
}

/// The dotted name `expr` spells (`optional`, `a.b`), when it's only names.
fn qualified_name(expr: &IdedExpr) -> Option<String> {
    match &expr.expr {
        Expr::Ident(name) => Some(name.clone()),
        Expr::Select(select) if !select.test => Some(format!(
            "{}.{}",
            qualified_name(&select.operand)?,
            select.field
        )),
        _ => None,
    }
}

/// How deep brackets nest in `source`, outside its string literals and comments, lexed as CEL lexes them.
pub(crate) fn bracket_depth(source: &str) -> usize {
    let bytes = source.as_bytes();
    let (mut at, mut depth, mut deepest) = (0, 0_usize, 0);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while bytes.get(at).is_some_and(|b| *b != b'\n') {
                    at += 1;
                }
            }
            b'"' | b'\'' => {
                at = string_end(bytes, at, is_raw(bytes, at));
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    deepest
}

/// Whether the string literal starting at `quote` is raw: its prefix, the letters and digits right before it, is `r`,
/// with or without `b`. Any other run is an identifier or a number, which ends before the quote.
fn is_raw(bytes: &[u8], quote: usize) -> bool {
    let start = bytes[..quote]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |at| at + 1);
    let prefix = bytes[start..quote].to_ascii_lowercase();
    matches!(prefix.as_slice(), b"r" | b"br" | b"rb")
}

/// Where the string literal starting at `quote` ends: past its closing quote, or the end of `bytes`.
fn string_end(bytes: &[u8], quote: usize, raw: bool) -> usize {
    let mark = bytes[quote];
    let triple = bytes.get(quote + 1) == Some(&mark) && bytes.get(quote + 2) == Some(&mark);
    let close: &[u8] = if triple { &[mark; 3] } else { &[mark] };
    let mut at = quote + close.len();
    while at < bytes.len() {
        if bytes[at..].starts_with(close) {
            return at + close.len();
        }
        at += if !raw && bytes[at] == b'\\' { 2 } else { 1 };
    }
    bytes.len()
}

/// What an expression reads: `item`, the item being derived, and `neighbors`, the items one link away with their links.
pub(crate) struct Input {
    context: Context<'static, 'static>,
}

impl Input {
    pub(crate) fn new(item: &Item, neighbors: &[Neighbor]) -> Self {
        let neighbors = neighbors
            .iter()
            .map(|n| {
                map([
                    (
                        "edge",
                        map([
                            ("rel", Cel::from(n.edge.rel.clone())),
                            ("from", Cel::from(n.edge.from.to_string())),
                            ("to", Cel::from(n.edge.to.to_string())),
                        ]),
                    ),
                    ("item", item_value(&n.item)),
                ])
            })
            .collect::<Vec<_>>();
        Self::of(item_value(item), Cel::List(Arc::new(neighbors)))
    }

    /// An item with no ID, kind or fields, and no neighbors.
    fn blank() -> Self {
        Self::of(Self::blank_item(), Cel::List(Arc::new(Vec::new())))
    }

    /// An item with no ID, kind or fields.
    fn blank_item() -> Cel {
        map([
            ("id", Cel::from(String::new())),
            ("kind", Cel::from(String::new())),
            ("deleted", Cel::Bool(false)),
            ("fields", map::<&str>([])),
        ])
    }

    fn of(item: Cel, neighbors: Cel) -> Self {
        let mut context = Context::with_env(Arc::clone(&ENV));
        context.add_variable_from_value("item", item);
        context.add_variable_from_value("neighbors", neighbors);
        Self { context }
    }

    /// What an aggregate's part reads: `item`, the linking item, alone.
    fn part(item: Cel) -> Self {
        let mut context = Context::with_env(Arc::clone(&ENV));
        context.add_variable_from_value("item", item);
        Self { context }
    }

    /// What a rule that settles a concurrent write reads: `item`, and `values`, the values written concurrently.
    fn settling(item: Cel, values: &[Scalar]) -> Self {
        let mut context = Context::with_env(Arc::clone(&ENV));
        context.add_variable_from_value("item", item);
        context.add_variable_from_value(
            "values",
            Cel::List(Arc::new(
                values.iter().map(|v| scalar_value(v, 0)).collect(),
            )),
        );
        Self { context }
    }
}

fn map<K: Into<String>>(entries: impl IntoIterator<Item = (K, Cel)>) -> Cel {
    let map: HashMap<Key, Cel> = entries
        .into_iter()
        .map(|(k, v)| (Key::from(k.into()), v))
        .collect();
    Cel::Map(Map { map: Arc::new(map) })
}

/// An item as CEL sees it: `id`, `kind`, `deleted` and `fields`; and, when the item records them (SDB-39),
/// `created_by` and `last_updated_by` (each `{name, email}`, `email` only when recorded) and `created_at` and
/// `last_updated_at` (milliseconds since the Unix epoch), to be read with `has()`.
fn item_value(item: &Item) -> Cel {
    let mut entries = vec![
        ("id", Cel::from(item.id().to_string())),
        ("kind", Cel::from(item.kind().as_str().to_owned())),
        ("deleted", Cel::Bool(item.is_deleted())),
        (
            "fields",
            map(item
                .fields()
                .map(|(name, value)| (name.to_owned(), field_value(value)))),
        ),
    ];
    for (key, author) in [
        ("created_by", item.created_by()),
        ("last_updated_by", item.last_updated_by()),
    ] {
        if let Some(author) = author {
            entries.push((key, author_value(author)));
        }
    }
    for (key, at) in [
        ("created_at", item.created_at()),
        ("last_updated_at", item.last_updated_at()),
    ] {
        if let Some(at) = at {
            entries.push((key, Cel::Int(at)));
        }
    }
    map(entries)
}

fn author_value(author: &Author) -> Cel {
    let mut entries = vec![("name", Cel::from(author.name.clone()))];
    if let Some(email) = &author.email {
        entries.push(("email", Cel::from(email.clone())));
    }
    map(entries)
}

/// A field as CEL sees it: a text as a string, a list as a list, a counter as a double.
fn field_value(value: &Value) -> Cel {
    match value {
        Value::Scalar(scalar) => scalar_value(scalar, 0),
        Value::Text(text) => Cel::from(text.clone()),
        Value::List(entries) => list_value(entries, 0),
        Value::Counter(n) => Cel::Float(*n),
    }
}

fn list_value(entries: &[Scalar], depth: usize) -> Cel {
    Cel::List(Arc::new(
        entries.iter().map(|s| scalar_value(s, depth + 1)).collect(),
    ))
}

fn scalar_value(scalar: &Scalar, depth: usize) -> Cel {
    if depth > MAX_VALUE_DEPTH {
        return Cel::Null;
    }
    match scalar {
        Scalar::Null => Cel::Null,
        Scalar::Bool(b) => Cel::Bool(*b),
        Scalar::Int(i) => Cel::Int(*i),
        Scalar::Float(f) => Cel::Float(*f),
        Scalar::String(s) => Cel::from(s.clone()),
        Scalar::List(entries) => list_value(entries, depth),
        Scalar::Map(entries) => map(entries
            .iter()
            .map(|(k, v)| (k.clone(), scalar_value(v, depth + 1)))),
    }
}

/// A result the index keeps: a bool, a number or a string; anything else, null included, is no value.
fn scalar_of(value: Cel) -> Option<Scalar> {
    match value {
        Cel::Bool(b) => Some(Scalar::Bool(b)),
        Cel::Int(i) => Some(Scalar::Int(i)),
        Cel::UInt(u) => i64::try_from(u).ok().map(Scalar::Int),
        Cel::Float(f) => Some(Scalar::Float(f)),
        Cel::String(s) => Some(Scalar::String(s.as_str().to_owned())),
        _ => None,
    }
}

/// A kind's expressions, compiled: what a store derives for its items itself.
#[derive(Debug, Clone, Default)]
pub(crate) struct KindRules {
    fields: Vec<(String, Expression)>,
    events: Vec<(String, EventExpressions)>,
    /// The rules that settle a concurrent write, by field (ADR-006).
    resolve: BTreeMap<String, Expression>,
    /// Whether any of its expressions may read `neighbors`.
    reads_neighbors: bool,
    /// What its expressions read of a neighbor.
    neighbor_reads: NeighborReads,
}

#[derive(Debug, Clone)]
struct EventExpressions {
    when: Expression,
    time: Expression,
    subject: Option<Expression>,
    group: Option<Expression>,
    actor: Option<Expression>,
}

impl KindRules {
    /// The kind's expressions, compiled; one that doesn't compile (written past a schema update's check) derives nothing.
    pub(crate) fn compile(schema: &KindSchema) -> Self {
        let fields = schema
            .expressions
            .iter()
            .filter_map(|(field, source)| Some((field.clone(), Expression::compile(source).ok()?)))
            .collect::<Vec<_>>();
        let events = schema
            .events
            .iter()
            .filter_map(|(name, rule)| Some((name.clone(), EventExpressions::compile(rule)?)))
            .collect::<Vec<_>>();
        let expressions = || {
            fields
                .iter()
                .map(|(_, e)| e)
                .chain(events.iter().flat_map(|(_, e)| e.expressions()))
        };
        let reads_neighbors = expressions().any(Expression::reads_neighbors);
        let neighbor_reads = NeighborReads::of(expressions());
        let resolve = schema
            .resolve
            .iter()
            .filter_map(|(field, source)| Some((field.clone(), Expression::compile(source).ok()?)))
            .collect();
        Self {
            fields,
            events,
            resolve,
            reads_neighbors,
            neighbor_reads,
        }
    }

    /// Whether it derives nothing: no derived field and no event.
    pub(crate) fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.events.is_empty()
    }

    /// Whether it has a rule that settles a concurrent write.
    pub(crate) fn settles(&self) -> bool {
        !self.resolve.is_empty()
    }

    /// The value `field`'s rule keeps of `values`, written concurrently to `item` (ADR-006): the one equal to what the
    /// rule gives. `None` when the field has no rule, or the rule declines (`null`, an error, or a value that isn't one
    /// of them).
    pub(crate) fn settle(&self, field: &str, item: &Item, values: &[Scalar]) -> Option<Scalar> {
        let rule = self.resolve.get(field)?;
        let chosen = rule.eval(&Input::settling(item_value(item), values)).ok()?;
        if chosen == Cel::Null {
            return None;
        }
        values
            .iter()
            .find(|value| scalar_value(value, 0) == chosen)
            .cloned()
    }

    /// Whether any of them may read `neighbors`: without, an item derives the same with none given.
    pub(crate) fn reads_neighbors(&self) -> bool {
        self.reads_neighbors
    }

    pub(crate) fn neighbor_reads(&self) -> &NeighborReads {
        &self.neighbor_reads
    }

    /// Adds what the expressions derive for `item` to `derived`: a field whose expression gives no value (an error,
    /// null, a list or a map) has none.
    pub(crate) fn apply(&self, item: &Item, neighbors: &[Neighbor], derived: &mut DerivedData) {
        let input = Input::new(item, neighbors);
        for (field, expression) in &self.fields {
            match expression.eval(&input).ok().and_then(scalar_of) {
                Some(value) => derived.fields.insert(field.clone(), value),
                None => derived.fields.remove(field),
            };
        }
        for (name, event) in &self.events {
            if let Some(event) = event.eval(name, &input) {
                derived.events.push(event);
            }
        }
    }
}

/// What the items of one kind give to one aggregate of another (ADR-008), compiled.
#[derive(Debug, Clone)]
pub(crate) struct PartRule {
    /// The kind that holds the aggregate.
    pub(crate) target: Kind,
    /// The aggregate's name.
    pub(crate) aggregate: String,
    /// The relation of the linking item's links that count.
    pub(crate) rel: String,
    when: Option<Expression>,
    /// A sum's value; `None` for a count.
    value: Option<Expression>,
}

impl PartRule {
    /// Every kind's parts, by the linking kind's name. An aggregate whose expression doesn't compile (written past a
    /// schema update's check) gives no parts.
    pub(crate) fn compile_all(kinds: &BTreeMap<Kind, KindSchema>) -> BTreeMap<Kind, Vec<Self>> {
        let mut parts: BTreeMap<Kind, Vec<Self>> = BTreeMap::new();
        for (target, schema) in kinds {
            for (name, aggregate) in &schema.aggregates {
                let compile = |source: Option<&str>| match source {
                    Some(source) => Expression::compile(source).ok().map(Some),
                    None => Some(None),
                };
                let (Some(when), Some(value)) = (
                    compile(aggregate.when_source()),
                    compile(aggregate.value_source()),
                ) else {
                    continue;
                };
                parts
                    .entry(Kind::from(aggregate.kind()))
                    .or_default()
                    .push(Self {
                        target: target.clone(),
                        aggregate: name.clone(),
                        rel: aggregate.rel().to_owned(),
                        when,
                        value: value.filter(|_| aggregate.combination() == Combination::Sum),
                    });
            }
        }
        parts
    }

    /// The part `item` gives: 1 for a count, a sum's value when it's a number, when `when` holds (or there is none).
    /// `None` when it gives none: `when` isn't true, or the value isn't a number. A deleted item gives none.
    pub(crate) fn part(&self, item: &Item) -> Option<PartValue> {
        if item.is_deleted() {
            return None;
        }
        let input = Input::part(item_value(item));
        if let Some(when) = &self.when
            && !matches!(when.eval(&input), Ok(Cel::Bool(true)))
        {
            return None;
        }
        let Some(value) = &self.value else {
            return Some(PartValue::Int(1));
        };
        match value.eval(&input).ok().and_then(scalar_of) {
            Some(Scalar::Int(n)) => Some(PartValue::Int(n)),
            Some(Scalar::Float(n)) => Some(PartValue::Float(n)),
            _ => None,
        }
    }
}

/// A part an item gives to an aggregate: a number, as the index keeps it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PartValue {
    Int(i64),
    Float(f64),
}

impl EventExpressions {
    fn compile(rule: &EventRule) -> Option<Self> {
        let optional = |source: &Option<String>| match source {
            Some(source) => Expression::compile(source).ok().map(Some),
            None => Some(None),
        };
        Some(Self {
            when: Expression::compile(&rule.when).ok()?,
            time: Expression::compile(&rule.time).ok()?,
            subject: optional(&rule.subject)?,
            group: optional(&rule.group)?,
            actor: optional(&rule.actor)?,
        })
    }

    fn expressions(&self) -> impl Iterator<Item = &Expression> {
        [
            Some(&self.when),
            Some(&self.time),
            self.subject.as_ref(),
            self.group.as_ref(),
            self.actor.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    /// The event, when `when` is true and `time` an integer; `subject`, `group` and `actor` when they are strings.
    fn eval(&self, name: &str, input: &Input) -> Option<Event> {
        if !matches!(self.when.eval(input), Ok(Cel::Bool(true))) {
            return None;
        }
        let Some(Scalar::Int(time)) = self.time.eval(input).ok().and_then(scalar_of) else {
            return None;
        };
        let string = |expression: &Option<Expression>| match expression
            .as_ref()
            .map(|e| e.eval(input).ok().and_then(scalar_of))
        {
            Some(Some(Scalar::String(s))) => Some(s),
            _ => None,
        };
        let mut event = Event::new(time, name).subject(string(&self.subject).unwrap_or_default());
        event.group = string(&self.group);
        event.actor = string(&self.actor);
        Some(event)
    }
}

#[cfg(test)]
mod tests;
