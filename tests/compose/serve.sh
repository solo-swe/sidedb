#!/bin/sh
# Creates the repository on the first start (it is kept across a restart), then serves it.
set -e
if [ ! -d /srv/data.git ]; then
    git init --bare --quiet /srv/data.git
    cp /pre-receive /srv/data.git/hooks/pre-receive
    chmod +x /srv/data.git/hooks/pre-receive
fi
exec git daemon --reuseaddr --base-path=/srv --export-all --enable=receive-pack --informative-errors /srv
