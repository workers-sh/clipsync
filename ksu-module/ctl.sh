#!/system/bin/sh
MODDIR="${0%/*}"
STATE_DIR="/data/local/tmp/clipsync"
LOG_FILE="$STATE_DIR/clipsync.log"
OLD_TOKEN="$MODDIR/token.txt" # up to 2.0 the only token; now they live in $STATE_DIR/tokens
APP=sh.workers.clipsync
STOP_FLAG="$MODDIR/manual_stop"
STOPPED='{"running":false,"paused":false,"pairings":[],"peers":[],"history":[]}'

# The daemon runs as "shell" and owns STATE_DIR. Root never writes there itself: through a
# planted symlink that would let any adb user overwrite system files.
as_shell() {
  if [ -z "$SHELL_USER" ]; then
    if su 2000 -c true >/dev/null 2>&1; then SHELL_USER=2000; else SHELL_USER=shell; fi
  fi
  su "$SHELL_USER" -c "umask 077; $1"
}

# The system must not be handed our own files as input or output: it may not touch them, and
# then the whole call fails. So the input is empty and the output goes through a pipe.

# Prints the uid of the quick panel app if what is installed is exactly what this module brings.
app_uid() {
  APK="$(pm path --user 0 $APP </dev/null 2>/dev/null | sed -n '1s/^package://p')"
  [ -n "$APK" ] && cmp -s "$APK" "$MODDIR/ClipSync.apk" || return 1
  pm list packages -U --user 0 $APP </dev/null 2>/dev/null | sed -n "s/^package:$APP uid:\([0-9]*\).*/\1/p"
}

install_app() {
  app_uid >/dev/null && return 0
  as_shell "cat > $STATE_DIR/app.apk && chmod 0644 $STATE_DIR/app.apk" < "$MODDIR/ClipSync.apk"
  # Some systems read only a file, others only a stream; a foreign signature needs a clean install.
  OUT="$(put_app)"
  echo "$OUT"
  case "$OUT" in
    *UPDATE_INCOMPATIBLE* | *VERSION_DOWNGRADE*)
      # The tile goes away together with the old app.
      pm uninstall --user 0 $APP </dev/null && rm -f "$MODDIR/tile_added"
      put_app
      ;;
  esac
  as_shell "rm -f $STATE_DIR/app.apk"
}

put_app() {
  pm install -r --user 0 "$STATE_DIR/app.apk" </dev/null 2>&1 && return 0
  cat "$MODDIR/ClipSync.apk" | pm install -r --user 0 -S "$(stat -c %s "$MODDIR/ClipSync.apk")" 2>&1
}

# Puts the tile into the quick panel once, so that a tile the user removed stays removed.
add_tile() {
  [ -f "$MODDIR/tile_added" ] && return 0
  cmd statusbar add-tile $APP/.ClipTile </dev/null && touch "$MODDIR/tile_added"
}

get_pids() {
  ps -ef | grep 'ClipSyncAndroid' | grep -v grep | awk '{print $2}'
}

is_running() {
  [ -n "$(get_pids)" ]
}

kill_daemon() {
  for p in $(get_pids); do
    kill "$p" 2>/dev/null
  done
  sleep 0.3
  for p in $(get_pids); do
    kill -9 "$p" 2>/dev/null
  done
}

stop_daemon() {
  touch "$STOP_FLAG"
  kill_daemon
}

install_dex() {
  as_shell "cat > $STATE_DIR/clipsync.dex && chmod 0400 $STATE_DIR/clipsync.dex" < "$MODDIR/clipsync.dex"
}

start_daemon() {
  rm -f "$STOP_FLAG"
  # The boot script, its watchdog and the user may all start it at once.
  exec 9>"$MODDIR/lock"
  flock 9 2>/dev/null
  if is_running; then
    return 0
  fi
  if ! as_shell "mkdir -p $STATE_DIR && chmod 0700 $STATE_DIR && cd $STATE_DIR && rm -f clipsync.dex token status.json manual_stop peer.txt scan.mark"; then
    echo "cannot run commands as the shell user" >&2
    return 1
  fi
  install_dex
  if [ ! -e "$STATE_DIR/tokens" ] && [ -f "$OLD_TOKEN" ]; then
    as_shell "cat > $STATE_DIR/tokens" < "$OLD_TOKEN"
  fi
  UID_ARG=""
  if [ -f "$MODDIR/ClipSync.apk" ]; then
    install_app 2>&1 | cat >"$MODDIR/app.log"
    APP_UID="$(app_uid)" && UID_ARG="--app-uid $APP_UID"
    [ -z "$UID_ARG" ] || add_tile 2>&1 | cat >>"$MODDIR/app.log"
  fi
  if [ -f "$STOP_FLAG" ]; then
    return 1 # stopped while the app was being installed
  fi
  as_shell "CLASSPATH=$STATE_DIR/clipsync.dex nohup app_process /system/bin ClipSyncAndroid --state-dir $STATE_DIR $UID_ARG >>$LOG_FILE 2>&1 </dev/null &" 9>&-
  sleep 0.6
  exec 9>&-
}

ctl_req() {
  KEY="$(head -c 64 "$STATE_DIR/ctl.key" 2>/dev/null | tr -dc '0-9a-f')"
  printf 'POST %s HTTP/1.0\r\nHost: 127.0.0.1\r\nX-Clip-Ctl: %s\r\n\r\n' "$1" "$KEY" |
    toybox nc 127.0.0.1 45892 2>/dev/null | sed '1,/^\r*$/d'
}

case "$1" in
  start)
    start_daemon && echo "started"
    ;;
  stop)
    stop_daemon
    echo "stopped"
    ;;
  restart)
    kill_daemon
    start_daemon && echo "restarted"
    ;;
  pause | resume | rediscover | cleanup | clear-history)
    ctl_req "/$1"
    ;;
  autoscreenshot-on | autoscreenshot-off | skipsensitive-on | skipsensitive-off)
    ctl_req "/${1%-*}/${1##*-}"
    ;;
  status)
    if is_running; then
      OUT="$(ctl_req "/status")"
      [ -n "$OUT" ] || OUT='{"running":true,"starting":true,"pairings":[],"peers":[],"history":[]}'
      echo "$OUT"
    else
      echo "$STOPPED"
    fi
    ;;
  pair | unpair)
    case "$2" in
      '' | *[!a-zA-Z0-9._-]*) echo '{"error":"invalid"}' ;;
      *) ctl_req "/$1/$2" ;;
    esac
    ;;
  open | scan)
    SCAN=false
    [ "$1" = scan ] && SCAN=true
    # am reports errors in its output, not in its exit code.
    case "$(am start --user 0 -n $APP/.SheetActivity --ez scan $SCAN </dev/null 2>&1)" in
      *Error*) echo "failed" ;;
      *) echo "ok" ;;
    esac
    ;;
  version)
    sed -n 's/^version=//p' "$MODDIR/module.prop"
    ;;
  logs)
    if [ -f "$LOG_FILE" ]; then
      tail -n 60 "$LOG_FILE"
    else
      echo "(no logs yet)"
    fi
    ;;
  clear-logs)
    as_shell ": > $LOG_FILE"
    echo "cleared"
    ;;
  *)
    echo "Usage: $0 {start|stop|restart|pause|resume|rediscover|cleanup|clear-history|status|version|pair TOKEN|unpair TAG|open|scan|logs|clear-logs|autoscreenshot-on|autoscreenshot-off|skipsensitive-on|skipsensitive-off}"
    ;;
esac
