#!/bin/sh
# Makes the packaged udev rule and module list take effect without a reboot,
# and gives the installing user access. Runs as root.
set -e

getent group input >/dev/null 2>&1 || groupadd --system input || true
modprobe uinput 2>/dev/null || true
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload-rules 2>/dev/null || true
  udevadm trigger --subsystem-match=input --subsystem-match=misc 2>/dev/null || true
fi

# The service for before sign-in, where somebody has it on.
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload 2>/dev/null || true
  systemctl try-restart 'portal-sign-in@*.service' 2>/dev/null || true
fi

user="${SUDO_USER:-}"
if [ -n "$user" ] && [ "$user" != root ] && id "$user" >/dev/null 2>&1; then
  if ! id -nG "$user" | tr ' ' '\n' | grep -qx input; then
    usermod -aG input "$user" || true
    echo "Portal: added $user to the 'input' group. Log out and back in for it to take effect."
  fi
else
  echo "Portal: give yourself access to the keyboard and mouse, then log out and back in:"
  echo "    sudo usermod -aG input \"\$USER\""
fi
