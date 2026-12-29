#!/bin/sh
# Switches off the service for before sign-in, for whoever had it on. Not on an
# upgrade: dpkg says "upgrade" then, and rpm how many versions stay behind.
case "${1:-}" in
  remove | 0)
    for unit in /etc/systemd/system/multi-user.target.wants/portal-sign-in@*.service; do
      [ -L "$unit" ] && systemctl disable --now "$(basename "$unit")" 2>/dev/null || true
    done
    ;;
esac
