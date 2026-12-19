# Runs the Android emulator setup.sh installed (mounted in, not copied) where /dev/kvm is reachable: a user outside
# the kvm group gets it through Docker. Only the libraries the emulator loads, from Ubuntu's own packages.
FROM ubuntu:24.04
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libpulse0 libnss3 libnspr4 libxcomposite1 libxcursor1 libxdamage1 libxi6 libxtst6 libxrandr2 \
        libasound2t64 libgl1 libegl1 libdbus-1-3 libxkbfile1 libbsd0 libx11-xcb1 libxcb-cursor0 libxkbcommon0 \
        libfontconfig1 libfreetype6 libtinfo6 libuuid1 \
    && rm -rf /var/lib/apt/lists/*
