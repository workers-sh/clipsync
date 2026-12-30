#!/system/bin/sh
MODDIR="${0%/*}"
STATE_DIR="/data/local/tmp/clipsync"
DEX_SRC="$MODDIR/clipsync.dex"
DEX_RUN="$STATE_DIR/clipsync.dex"
LOG_FILE="$STATE_DIR/clipsync.log"
STATUS_FILE="$STATE_DIR/status.json"
TOKEN_FILE="$MODDIR/token.txt"
STOP_FLAG="$STATE_DIR/manual_stop"

get_token() {
  if [ -f "$TOKEN_FILE" ]; then
    tr -d '\r\n ' < "$TOKEN_FILE"
  else
    echo "clipsync-local-secret"
  fi
}

get_pids() {
  ps -ef | grep 'ClipSyncAndroid' | grep -v grep | awk '{print $2}'
}

is_running() {
  [ -n "$(get_pids)" ]
}

stop_daemon() {
  touch "$STOP_FLAG" 2>/dev/null
  for p in $(get_pids); do
    kill "$p" 2>/dev/null
  done
  sleep 0.3
  for p in $(get_pids); do
    kill -9 "$p" 2>/dev/null
  done
  echo '{"running":false,"paused":false,"peerIp":null,"peerReachable":false,"history":[]}' > "$STATUS_FILE" 2>/dev/null
}

start_daemon() {
  rm -f "$STOP_FLAG"
  if is_running; then
    return 0
  fi
  mkdir -p "$STATE_DIR"
  cp -f "$DEX_SRC" "$DEX_RUN"
  chmod 0755 "$STATE_DIR"
  chmod 0644 "$DEX_RUN"
  chown -R 2000:2000 "$STATE_DIR"

  TOKEN="$(get_token)"
  CMD="nohup env CLASSPATH=$DEX_RUN app_process /system/bin ClipSyncAndroid --token $TOKEN --state-dir $STATE_DIR >$LOG_FILE 2>&1 </dev/null &"

  if su 2000 -c "$CMD" 2>/dev/null; then
    :
  elif su shell -c "$CMD" 2>/dev/null; then
    :
  else
    sh -c "$CMD"
  fi
  sleep 0.6
}

ctl_req() {
  PATH_REQ="$1"
  printf "POST %s HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n" "$PATH_REQ" | toybox nc 127.0.0.1 45892 2>/dev/null | sed '1,/^\r*$/d'
}

case "$1" in
  start)
    start_daemon
    echo "started"
    ;;
  stop)
    stop_daemon
    echo "stopped"
    ;;
  restart)
    stop_daemon
    rm -f "$STOP_FLAG"
    start_daemon
    echo "restarted"
    ;;
  pause)
    ctl_req "/pause"
    ;;
  resume)
    ctl_req "/resume"
    ;;
  autoscreenshot-on)
    ctl_req "/autoscreenshot/on"
    ;;
  autoscreenshot-off)
    ctl_req "/autoscreenshot/off"
    ;;
  rediscover)
    ctl_req "/rediscover"
    ;;
  cleanup)
    ctl_req "/cleanup"
    ;;
  status)
    if is_running; then
      OUT="$(ctl_req "/status")"
      if [ -n "$OUT" ]; then
        echo "$OUT"
      elif [ -f "$STATUS_FILE" ]; then
        cat "$STATUS_FILE"
      else
        echo '{"running":true,"starting":true,"history":[]}'
      fi
    else
      echo '{"running":false,"paused":false,"peerIp":null,"peerReachable":false,"history":[]}'
    fi
    ;;
  get-token)
    get_token
    ;;
  set-token)
    NEW_TOK="$(echo "$2" | tr -d '\r\n ')"
    if [ -n "$NEW_TOK" ]; then
      printf '%s\n' "$NEW_TOK" > "$TOKEN_FILE"
      stop_daemon
      rm -f "$STOP_FLAG"
      start_daemon
      echo "ok"
    else
      echo "empty"
    fi
    ;;
  logs)
    if [ -f "$LOG_FILE" ]; then
      tail -n 60 "$LOG_FILE"
    else
      echo "(no logs yet)"
    fi
    ;;
  clear-logs)
    : > "$LOG_FILE" 2>/dev/null
    echo "cleared"
    ;;
  *)
    echo "Usage: $0 {start|stop|restart|pause|resume|rediscover|status|get-token|set-token|logs|clear-logs}"
    ;;
esac
