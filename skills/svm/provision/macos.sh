#!/bin/sh
# Sets up base-macos, as root: Xcode's Command Line Tools and Homebrew, sudo without a password,
# and nothing that runs in the background on its own. $1 is the machine's account.

set -eu
account=${1:?the account}
home=$(dscl . -read "/Users/$account" NFSHomeDirectory | awk '{ print $2 }')

echo "==> sudo without a password"
echo "$account ALL=(ALL) NOPASSWD: ALL" > /etc/sudoers.d/90-svm-vms
chmod 440 /etc/sudoers.d/90-svm-vms

echo "==> Nothing updates, indexes or sleeps on its own"
mdutil -a -i off > /dev/null 2>&1 || true
softwareupdate --schedule off > /dev/null 2>&1 || true
for key in AutomaticCheckEnabled AutomaticDownload AutomaticallyInstallMacOSUpdates CriticalUpdateInstall ConfigDataInstall; do
    defaults write /Library/Preferences/com.apple.SoftwareUpdate "$key" -bool false
done
defaults write /Library/Preferences/com.apple.commerce AutoUpdate -bool false
pmset -a sleep 0 displaysleep 0 disksleep 0 powernap 0 > /dev/null 2>&1 || true
sudo -u "$account" -H defaults -currentHost write com.apple.screensaver idleTime -int 0 || true
# A new machine starts at an empty desktop: nothing that was open when the base was saved reopens.
sudo -u "$account" -H defaults write -g NSQuitAlwaysKeepsWindows -bool false
sudo -u "$account" -H defaults write com.apple.loginwindow TALLogoutSavesState -bool false

echo "==> Installing the Command Line Tools"
if ! xcode-select -p > /dev/null 2>&1; then
    marker=/tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
    touch "$marker"
    label=$(softwareupdate -l 2>&1 | sed -n 's/^\* Label: \(Command Line Tools.*\)$/\1/p' | sort -V | tail -n 1)
    [ -n "$label" ] || { echo "Software Update offers no Command Line Tools." >&2; exit 1; }
    softwareupdate -i "$label"
    rm -f "$marker"
fi
xcode-select -p

echo "==> Installing Homebrew"
if [ ! -x /opt/homebrew/bin/brew ]; then
    script=$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)
    sudo -u "$account" -H env NONINTERACTIVE=1 /bin/bash -c "$script"
fi
echo /opt/homebrew/bin > /etc/paths.d/10-homebrew
grep -q 'brew shellenv' "$home/.zprofile" 2> /dev/null ||
    echo 'eval "$(/opt/homebrew/bin/brew shellenv)"' >> "$home/.zprofile"
chown "$account" "$home/.zprofile"
sudo -u "$account" -H /opt/homebrew/bin/brew analytics off
sudo -u "$account" -H /opt/homebrew/bin/brew cleanup --prune=all > /dev/null 2>&1 || true

echo "==> Making it small"
rm -rf "$home/Library/Caches/Homebrew" "$home/provision.sh" /Library/Updates/* 2> /dev/null || true
