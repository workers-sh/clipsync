#!/system/bin/sh
MODDIR="${0%/*}"
echo "- Restarting ClipSync..."
"$MODDIR/ctl.sh" restart
sleep 1
echo "- Status:"
"$MODDIR/ctl.sh" status
