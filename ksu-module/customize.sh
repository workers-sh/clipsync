#!/system/bin/sh
ui_print "- Installing ClipSync KernelSU module..."

set_perm_recursive "$MODPATH" 0 0 0755 0644
set_perm "$MODPATH/service.sh" 0 0 0755
set_perm "$MODPATH/action.sh" 0 0 0755
set_perm "$MODPATH/ctl.sh" 0 0 0755
set_perm "$MODPATH/uninstall.sh" 0 0 0755

# Preserve existing token across module upgrades; ctl.sh creates one on fresh install and
# replaces tokens that are too short or publicly known
if [ -f /data/adb/modules/clipsync/token.txt ]; then
  cp -f /data/adb/modules/clipsync/token.txt "$MODPATH/token.txt"
  chmod 0600 "$MODPATH/token.txt"
  ui_print "- Preserved existing sync token"
else
  ui_print "- A sync token will be generated (view/edit in KernelSU WebUI)"
fi

# Stop any temporary manual instance from /data/local/tmp
for p in $(ps -ef | grep ClipSyncAndroid | grep -v grep | awk '{print $2}'); do
  kill "$p" 2>/dev/null
done

ui_print "- Version 2 needs clipsync-desktop 2.x on the computer"
ui_print "- ClipSync installed! Reboot or open WebUI to start."
