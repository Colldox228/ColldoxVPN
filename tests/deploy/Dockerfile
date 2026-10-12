# Ubuntu 24.04 with systemd as PID 1: a stand-in for a fresh VPS (tests/deploy/run.sh).
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus iproute2 nftables curl ca-certificates kmod udev procps && \
    rm -rf /var/lib/apt/lists/* && \
    systemctl mask systemd-logind.service getty.target console-getty.service systemd-udevd.service systemd-networkd-wait-online.service
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
