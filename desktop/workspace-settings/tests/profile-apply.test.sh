#!/usr/bin/env bash
# Runs the profile-apply document test headlessly (no bus, no display needed).
#   bash workspace-settings/tests/profile-apply.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
exec gjs -m "$HERE/profile-apply.test.js"
