#!/system/bin/sh
for p in $(ps -ef | grep 'ClipSyncAndroid' | grep -v grep | awk '{print $2}'); do
  kill "$p" 2>/dev/null
done
rm -rf /data/local/tmp/clipsync /data/local/tmp/clipsync.dex /data/local/tmp/clipsync.log /data/local/tmp/clipsync_peer

# This runs early at boot, before apps can be removed
(
  while [ "$(getprop sys.boot_completed)" != "1" ]; do sleep 2; done
  pm uninstall sh.workers.clipsync
) >/dev/null 2>&1 &
