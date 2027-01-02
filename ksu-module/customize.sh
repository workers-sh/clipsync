#!/system/bin/sh
ui_print "- Installing ClipSync KernelSU module..."

set_perm_recursive "$MODPATH" 0 0 0755 0644
set_perm "$MODPATH/service.sh" 0 0 0755
set_perm "$MODPATH/action.sh" 0 0 0755
set_perm "$MODPATH/ctl.sh" 0 0 0755
set_perm "$MODPATH/uninstall.sh" 0 0 0755

# A token from 2.0 and the fact that the tile was already added outlive the upgrade
for f in token.txt tile_added; do
  if [ -f "/data/adb/modules/clipsync/$f" ]; then
    cp -f "/data/adb/modules/clipsync/$f" "$MODPATH/$f"
    chmod 0600 "$MODPATH/$f"
  fi
done

# Stop any temporary manual instance from /data/local/tmp
for p in $(ps -ef | grep ClipSyncAndroid | grep -v grep | awk '{print $2}'); do
  kill "$p" 2>/dev/null
done

ui_print "- Version 2 needs clipsync-desktop 2.x on the computer"
ui_print "- ClipSync installed! Reboot to start; the tile appears in the quick panel."
