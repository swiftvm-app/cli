#!/bin/sh
# Sets up base-linux: Ubuntu 24.04 with the Xfce desktop (from svm's xfce script), as root.
# $1 is the machine's account.
#
# Every machine of every project stands on this image, so what goes in is what most projects
# need, and nothing runs in the background that would slow a start or write to each machine's
# own layer.

set -eu
account=${1:?the account}
export DEBIAN_FRONTEND=noninteractive
apt_get() {
    apt-get -y -o DPkg::Lock::Timeout=900 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold "$@"
}

echo "==> Nothing updates itself"
systemctl disable --now unattended-upgrades.service apt-daily.timer apt-daily-upgrade.timer \
    man-db.timer motd-news.timer fwupd-refresh.timer update-notifier-download.timer \
    update-notifier-motd.timer 2> /dev/null || true
apt_get purge unattended-upgrades update-notifier update-manager 2> /dev/null || true
if command -v snap > /dev/null; then
    snap refresh --hold 2> /dev/null || true
fi

echo "==> Installing the tools"
apt_get update
apt_get install --no-install-recommends \
    build-essential pkg-config git curl wget ca-certificates gnupg jq unzip zip xz-utils \
    python3 python3-pip python3-venv rsync openssh-client docker.io docker-buildx docker-compose-v2
usermod -aG docker "$account"
# Docker starts when something first uses it, not with every machine.
systemctl disable docker.service containerd.service 2> /dev/null || true
systemctl enable docker.socket

echo "==> Making it small"
apt_get autoremove --purge
apt-get clean
rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/* /home/"$account"/provision.sh
journalctl --rotate > /dev/null 2>&1 || true
journalctl --vacuum-time=1s > /dev/null 2>&1 || true
fstrim -av
