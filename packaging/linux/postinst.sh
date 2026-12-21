#!/bin/sh
# Keybard Overlay's .deb: apply the Svalboard udev rule now, so a board already plugged in can
# be opened without a reboot (unplug and replug it if it still can't).
udevadm control --reload-rules 2>/dev/null || true
udevadm trigger --subsystem-match=hidraw --action=change 2>/dev/null || true
exit 0
