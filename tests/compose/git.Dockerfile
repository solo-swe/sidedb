# The compose tests' git server: one bare repository served by git daemon, pushes allowed, no authentication (it
# listens only on the tests' own network).
FROM alpine:3
RUN apk add --no-cache git git-daemon
COPY pre-receive serve.sh /
CMD ["/bin/sh", "/serve.sh"]
