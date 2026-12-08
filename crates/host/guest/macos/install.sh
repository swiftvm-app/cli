#!/bin/sh
# Install the guest tools from the read-only guest tools volume.
set -eu
cd "$(dirname "$0")"
if [ "$(id -u)" != 0 ]; then
    echo 'Run this installer with sudo.' >&2
    exit 1
fi
user=$(cat account)
if ! /usr/bin/id "$user" >/dev/null 2>&1; then
    echo "Create the account $user before installing the guest tools." >&2
    exit 1
fi
label=app.swiftvm.@NAME@-agent
helpers=/Library/PrivilegedHelperTools
plist=/Library/LaunchDaemons/$label.plist
/usr/bin/install -d -m 0755 -o root -g wheel "$helpers"
/usr/bin/install -m 0755 -o root -g wheel agent "$helpers/$label.new"
/bin/mv -f "$helpers/$label.new" "$helpers/$label"
/usr/bin/install -m 0644 -o root -g wheel agent.plist "$plist"
/bin/launchctl bootout "system/$label" >/dev/null 2>&1 || true
/bin/launchctl enable "system/$label"
/bin/launchctl bootstrap system "$plist"
# The agent also runs in the session of whoever is logged in, where the screen can be read. The
# agent puts that in place itself when it is first asked to read the screen; doing it here has it
# there for the first login after setup. Without it the agent still works, and does that later.
"$helpers/$label" session-install "$user" || true
