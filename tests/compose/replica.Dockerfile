# A replica of the compose tests: git, and the replica program mounted from the host. The host's Ubuntu release, so
# the program built there links against the same C library.
FROM ubuntu:26.04
RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates \
    && rm -rf /var/lib/apt/lists/*
