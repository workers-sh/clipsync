#!/system/bin/sh
for p in $(ps -ef | grep 'ClipSyncAndroid' | grep -v grep | awk '{print $2}'); do
  kill "$p" 2>/dev/null
done
rm -rf /data/local/tmp/clipsync /data/local/tmp/clipsync.dex /data/local/tmp/clipsync.log /data/local/tmp/clipsync_peer
