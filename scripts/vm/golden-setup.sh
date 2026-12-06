#!/bin/bash
# One-time guest setup for the zvm golden image. Run inside the VM by
# `zvm golden` (as admin, via tart exec). Arg 1: the host's ssh public key.
# Safe to run again.
set -euo pipefail
PUBKEY="${1:-}"

# ssh: key login for `zvm ssh` (password admin/admin still works).
if [ -n "$PUBKEY" ]; then
    mkdir -p ~/.ssh && chmod 700 ~/.ssh
    touch ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys
    grep -qxF "$PUBKEY" ~/.ssh/authorized_keys || echo "$PUBKEY" >> ~/.ssh/authorized_keys
fi

# Screen Recording. The Cirrus images (SIP off) already grant
# kTCCServiceScreenCapture to tart-guest-agent and sshd-keygen-wrapper in the
# system TCC.db; make sure, then silence macOS 15+'s "is requesting to bypass
# the system private window picker" alert, which otherwise pops up over the
# screen on the first capture and again every 30 days.
TCC="/Library/Application Support/com.apple.TCC/TCC.db"
for c in /opt/homebrew/Cellar/tart-guest-agent/*/bin/tart-guest-agent /usr/libexec/sshd-keygen-wrapper; do
    [ -e "$c" ] || continue
    for svc in kTCCServiceScreenCapture kTCCServiceAccessibility kTCCServicePostEvent; do
        sudo sqlite3 "$TCC" "INSERT OR IGNORE INTO access (service, client, client_type, auth_value, auth_reason, auth_version, flags) VALUES ('$svc', '$c', 1, 2, 4, 1, 0);" 2>/dev/null || true
    done
done
python3 - <<'EOF'
import datetime, glob, os, plistlib
p = os.path.expanduser("~/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist")
try:
    with open(p, "rb") as f:
        d = plistlib.load(f)
except Exception:
    d = {}
far = datetime.datetime(2100, 1, 1)
for c in glob.glob("/opt/homebrew/Cellar/tart-guest-agent/*/bin/tart-guest-agent") + [
        "/usr/libexec/sshd-keygen-wrapper", "/usr/sbin/screencapture"]:
    d[c] = {"kScreenCaptureAlertableUsageCount": 1, "kScreenCaptureApprovalLastAlerted": far,
            "kScreenCaptureApprovalLastUsed": far, "kScreenCapturePrivacyHintDate": far,
            "kScreenCapturePrivacyHintPolicy": 2**31}
os.makedirs(os.path.dirname(p), exist_ok=True)
with open(p, "wb") as f:
    plistlib.dump(d, f)
EOF

# A quiet, stable desktop: no sleep, no screensaver, no window restoration,
# no desktop widgets, no Spotlight indexing or update checks churning the CPU.
sudo pmset -a sleep 0 displaysleep 0 disksleep 0 >/dev/null
defaults -currentHost write com.apple.screensaver idleTime -int 0
defaults write com.apple.screensaver askForPassword -int 0
defaults write -g NSQuitAlwaysKeepsWindows -bool false
defaults write -g ApplePersistence -bool false
defaults write com.apple.loginwindow TALLogoutSavesState -bool false
defaults write com.apple.WindowManager StandardHideWidgets -bool true
defaults write com.apple.WindowManager StageManagerHideWidgets -bool true
defaults write com.apple.WindowManager EnableStandardClickToShowDesktop -bool false
sudo mdutil -a -i off >/dev/null 2>&1 || true
sudo softwareupdate --schedule off >/dev/null 2>&1 || true
killall "System Settings" TextEdit 2>/dev/null || true

# zenteru's plugins need Python 3.11+ (it looks in /opt/homebrew/bin first).
if ! /opt/homebrew/bin/python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))' 2>/dev/null; then
    brew install --quiet python@3.13 >/dev/null
fi
/opt/homebrew/bin/python3 --version
