#!/system/bin/sh
MODDIR="${0%/*}"
STATE_DIR="/data/local/tmp/clipsync"
STOP_FLAG="$STATE_DIR/manual_stop"

# Wait for Android boot & storage ready
while [ "$(getprop sys.boot_completed)" != "1" ]; do
  sleep 2
done
sleep 5

"$MODDIR/ctl.sh" start

# Lightweight watchdog: restart if crashed (unless stopped manually)
while true; do
  sleep 30
  if [ ! -f "$STOP_FLAG" ]; then
    if ! ps -ef | grep 'ClipSyncAndroid' | grep -v grep >/dev/null 2>&1; then
      "$MODDIR/ctl.sh" start
    fi
  fi
done
