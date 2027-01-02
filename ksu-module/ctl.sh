#!/system/bin/sh
MODDIR="${0%/*}"
STATE_DIR="/data/local/tmp/clipsync"
LOG_FILE="$STATE_DIR/clipsync.log"
TOKEN_FILE="$MODDIR/token.txt"
STOP_FLAG="$MODDIR/manual_stop"
STOPPED='{"running":false,"paused":false,"peers":[],"history":[]}'

# The daemon runs as "shell" and owns STATE_DIR. Root never writes there itself: through a
# planted symlink that would let any adb user overwrite system files.
as_shell() {
  if [ -z "$SHELL_USER" ]; then
    if su 2000 -c true >/dev/null 2>&1; then SHELL_USER=2000; else SHELL_USER=shell; fi
  fi
  su "$SHELL_USER" -c "umask 077; $1"
}

valid_token() {
  case "$1" in
    clipsync-local-secret | *[!a-zA-Z0-9._-]*) return 1 ;;
  esac
  [ "${#1}" -ge 16 ]
}

save_token() {
  (umask 077; printf '%s\n' "$1" > "$TOKEN_FILE.tmp") && mv -f "$TOKEN_FILE.tmp" "$TOKEN_FILE"
}

# Prints the token; replaces a missing, short or publicly known one.
get_token() {
  TOKEN="$(tr -d '\r\n ' < "$TOKEN_FILE" 2>/dev/null)"
  if ! valid_token "$TOKEN"; then
    TOKEN="$(tr -d '\n-' < /proc/sys/kernel/random/uuid)"
    save_token "$TOKEN"
  fi
  echo "$TOKEN"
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
  if is_running; then
    return 0
  fi
  if ! as_shell "mkdir -p $STATE_DIR && chmod 0700 $STATE_DIR && cd $STATE_DIR && rm -f clipsync.dex token status.json manual_stop peer.txt"; then
    echo "cannot run commands as the shell user" >&2
    return 1
  fi
  install_dex
  get_token | as_shell "cat > $STATE_DIR/token"
  as_shell "CLASSPATH=$STATE_DIR/clipsync.dex nohup app_process /system/bin ClipSyncAndroid --state-dir $STATE_DIR >>$LOG_FILE 2>&1 </dev/null &"
  sleep 0.6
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
  pause | resume | rediscover | cleanup)
    ctl_req "/$1"
    ;;
  autoscreenshot-on | autoscreenshot-off | skipsensitive-on | skipsensitive-off)
    ctl_req "/${1%-*}/${1##*-}"
    ;;
  status)
    if is_running; then
      OUT="$(ctl_req "/status")"
      [ -n "$OUT" ] || OUT='{"running":true,"starting":true,"peers":[],"history":[]}'
      echo "$OUT"
    else
      echo "$STOPPED"
    fi
    ;;
  get-token)
    get_token
    ;;
  set-token)
    NEW_TOK="$(printf '%s' "$2" | tr -d '\r\n ')"
    if valid_token "$NEW_TOK"; then
      save_token "$NEW_TOK"
      kill_daemon
      start_daemon && echo "ok"
    else
      echo "invalid"
    fi
    ;;
  scan-start)
    # For managers that give web pages no camera: take a photo with the camera app instead.
    as_shell "mkdir -p $STATE_DIR && touch $STATE_DIR/scan.mark && am start -a android.media.action.STILL_IMAGE_CAMERA" >/dev/null 2>&1 && echo "ok"
    ;;
  scan-photo)
    # Prints the newest photo taken since scan-start as a base64 JPEG, if there is one.
    [ -f "$STATE_DIR/clipsync.dex" ] || install_dex
    as_shell "
      cd $STATE_DIR || exit 1
      photo=\$(find /sdcard/DCIM /sdcard/Pictures -type f -newer scan.mark ! -name '.*' -exec ls -t {} + 2>/dev/null | head -n 1)
      [ -n \"\$photo\" ] && CLASSPATH=$STATE_DIR/clipsync.dex app_process /system/bin ClipSyncPhoto \"\$photo\" 2>/dev/null"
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
    echo "Usage: $0 {start|stop|restart|pause|resume|rediscover|cleanup|status|version|get-token|set-token TOKEN|scan-start|scan-photo|logs|clear-logs|autoscreenshot-on|autoscreenshot-off|skipsensitive-on|skipsensitive-off}"
    ;;
esac
