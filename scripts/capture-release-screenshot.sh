#!/usr/bin/env bash
# Captures Linux screenshots of Zmail under an X server (normally Xvfb).
#
#   scripts/capture-release-screenshot.sh OUTPUT_PATH
#       The release screenshot: starts the live mail harness (Docker),
#       syncs its IMAP account and captures the main window.
#
#   scripts/capture-release-screenshot.sh --matrix OUTPUT_DIR [STATE...]
#       The UI screenshot matrix: one PNG per UI state, named after the
#       state, with no harness or network. Each state launches
#       `zmail-app launch-ui-fixture VIEW THEME`, which opens an in-memory
#       store seeded with synthetic mail in that view. Pass state names to
#       capture only those; `--list` prints them.
#
# Both modes expect a running X server in DISPLAY with room for a
# 1920x1080 window in matrix mode, for example:
#
#   cargo build -p zmail-app --release --locked
#   xvfb-run -a --server-args="-screen 0 2560x1440x24" \
#     scripts/capture-release-screenshot.sh --matrix artifacts/ui-screenshots
#
# Requires openbox, xdotool and ImageMagick's `import`. ZMAIL_APP_BINARY
# overrides the binary (default target/release/zmail-app) and
# ZMAIL_CAPTURE_LOG_DIR the directory for the app and openbox logs.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
# shellcheck source=scripts/x11-capture-session.sh
source "${SCRIPT_DIR}/x11-capture-session.sh"
APP_BINARY="${ZMAIL_APP_BINARY:-${REPO_ROOT}/target/release/zmail-app}"
WINDOW_TITLE="Zmail"
LOG_DIR="${ZMAIL_CAPTURE_LOG_DIR:-${TMPDIR:-/tmp}}"
APP_LOG="${LOG_DIR}/zmail-release-screenshot-app.log"
OPENBOX_LOG="${LOG_DIR}/zmail-release-screenshot-openbox.log"
APP_PID=""
OPENBOX_PID=""
HARNESS_STARTED=0

# The matrix: NAME VIEW THEME WIDTH HEIGHT [POINTER_X POINTER_Y]. 1440x920
# is the app's default window size. With a pointer position (in window
# coordinates) the mouse rests there before the capture, to show a hover
# state such as a message row's quick actions, or the reader's overlay
# scrollbar, which hides while idle. The inbox and reader are also captured at each layout
# breakpoint: 720 (one pane at a time), 900 (sidebar as an overlay) and
# 1920 (wide); `sidebar` is the overlay open at 900. `reader-bottom` is the
# reader below the message list, at 1440 and at 900. `accounts` is three
# accounts with nested folders on the Unified Inbox, and `command-palette`
# is the palette open over it; `cheat-sheet` is the keyboard shortcuts with
# the Gmail keymap on. The compose views are
# captured from their compose window (see window_title_for), at its default
# 760x680, and the settings views from the Settings window. A VIEW of
# `VIEW@SIZE` opens that view at a text size in percent (Settings →
# Appearance → Text size); the main views are captured at 150% and 200% in
# a 1280x800 window.
MATRIX=(
  "empty-dark empty dark 1440 920"
  "empty-light empty light 1440 920"
  "inbox-dark inbox dark 1440 920"
  "inbox-light inbox light 1440 920"
  "inbox-compact-dark inbox-compact dark 1440 920"
  "inbox-compact-light inbox-compact light 1440 920"
  "inbox-hover-dark inbox dark 1440 920 470 240"
  "inbox-hover-light inbox light 1440 920 470 240"
  "inbox-empty-dark inbox-empty dark 1440 920"
  "inbox-empty-light inbox-empty light 1440 920"
  "inbox-high-contrast inbox-high-contrast dark 1440 920"
  "syncing-dark syncing dark 1440 920"
  "syncing-light syncing light 1440 920"
  "outbox-dark outbox dark 1440 920"
  "outbox-light outbox light 1440 920"
  "outbox-compact-dark outbox-compact dark 1440 920"
  "outbox-compact-light outbox-compact light 1440 920"
  "outbox-scheduled-dark outbox-scheduled dark 1440 920"
  "outbox-scheduled-light outbox-scheduled light 1440 920"
  "reader-dark reader dark 1440 920"
  "reader-light reader light 1440 920"
  "reader-bottom-dark reader-bottom dark 1440 920"
  "reader-bottom-light reader-bottom light 1440 920"
  "reader-expanded-dark reader-expanded dark 1440 920"
  "reader-expanded-light reader-expanded light 1440 920"
  "reader-scrollbar-dark reader-expanded dark 1440 920 1434 500"
  "reader-scrollbar-light reader-expanded light 1440 920 1434 500"
  "reader-long-dark reader-long dark 1440 920"
  "reader-long-light reader-long light 1440 920"
  "reader-selection-dark reader-selection dark 1440 920"
  "reader-selection-light reader-selection light 1440 920"
  "reader-link-warning-dark reader-link-warning dark 1440 920"
  "reader-link-warning-light reader-link-warning light 1440 920"
  "reader-unsubscribe-dark reader-unsubscribe dark 1440 920"
  "reader-unsubscribe-light reader-unsubscribe light 1440 920"
  "reader-reply-dark reader-reply dark 1440 920"
  "reader-reply-light reader-reply light 1440 920"
  "reader-html-dark reader-html dark 1440 920"
  "reader-html-light reader-html light 1440 920"
  "compose-dark compose dark 760 680"
  "compose-light compose light 760 680"
  "compose-invalid-dark compose-invalid dark 760 680"
  "compose-invalid-light compose-invalid light 760 680"
  "compose-invalid-send-dark compose-invalid-send dark 760 680"
  "compose-no-subject-dark compose-no-subject dark 760 680"
  "compose-send-later-dark compose-send-later dark 760 680"
  "compose-send-later-light compose-send-later light 760 680"
  "compose-reply-to-dark compose-reply-to dark 760 680"
  "compose-reply-to-light compose-reply-to light 760 680"
  "compose-recipients-dark compose-recipients dark 760 680"
  "compose-recipients-light compose-recipients light 760 680"
  "compose-templates-dark compose-templates dark 760 680"
  "compose-templates-light compose-templates light 760 680"
  "undo-send-dark undo-send dark 1440 920"
  "undo-send-light undo-send light 1440 920"
  "account-setup-dark account-setup dark 640 780"
  "account-setup-light account-setup light 640 780"
  "onboarding-provider-dark onboarding-provider dark 1440 920"
  "onboarding-provider-light onboarding-provider light 1440 920"
  "onboarding-credentials-dark onboarding-credentials dark 1440 920"
  "onboarding-credentials-light onboarding-credentials light 1440 920"
  "onboarding-google-guide-dark onboarding-google-guide dark 1440 920"
  "onboarding-google-guide-light onboarding-google-guide light 1440 920"
  "onboarding-google-guide-invalid-dark onboarding-google-guide-invalid dark 1440 920"
  "onboarding-discovering-dark onboarding-discovering dark 1440 920"
  "onboarding-consent-dark onboarding-consent dark 1440 920"
  "onboarding-consent-light onboarding-consent light 1440 920"
  "onboarding-result-dark onboarding-result dark 1440 920"
  "onboarding-result-outside-domain-dark onboarding-result-outside-domain dark 1440 920"
  "onboarding-result-outside-domain-light onboarding-result-outside-domain light 1440 920"
  "onboarding-manual-dark onboarding-manual dark 1440 920"
  "onboarding-manual-light onboarding-manual light 1440 920"
  "onboarding-manual-cleartext-dark onboarding-manual-cleartext dark 1440 920"
  "onboarding-sign-in-refused-dark onboarding-sign-in-refused dark 1440 920"
  "onboarding-sign-in-refused-light onboarding-sign-in-refused light 1440 920"
  "onboarding-browser-sign-in-dark onboarding-browser-sign-in dark 1440 920"
  "onboarding-browser-sign-in-light onboarding-browser-sign-in light 1440 920"
  "onboarding-colour-dark onboarding-colour dark 1440 920"
  "onboarding-colour-light onboarding-colour light 1440 920"
  "onboarding-syncing-dark onboarding-syncing dark 1440 920"
  "onboarding-edit-servers-dark onboarding-edit-servers dark 1440 920"
  "onboarding-edit-servers-light onboarding-edit-servers light 1440 920"
  "onboarding-manual-dark-720 onboarding-manual dark 720 720"
  "inbox-dark-720 inbox dark 720 720"
  "inbox-light-720 inbox light 720 720"
  "reader-dark-720 reader dark 720 720"
  "reader-light-720 reader light 720 720"
  "inbox-dark-900 inbox dark 900 720"
  "inbox-light-900 inbox light 900 720"
  "reader-dark-900 reader dark 900 720"
  "reader-light-900 reader light 900 720"
  "reader-bottom-dark-900 reader-bottom dark 900 720"
  "sidebar-dark-900 sidebar dark 900 720"
  "sidebar-light-900 sidebar light 900 720"
  "accounts-dark accounts dark 1440 920"
  "accounts-light accounts light 1440 920"
  "multi-select-dark multi-select dark 1440 920"
  "multi-select-light multi-select light 1440 920"
  "privacy-mode-dark privacy-mode dark 1440 920"
  "privacy-mode-light privacy-mode light 1440 920"
  "delete-for-good-dark delete-for-good dark 1440 920"
  "delete-for-good-light delete-for-good light 1440 920"
  "snooze-picker-dark snooze-picker dark 1440 920"
  "snooze-picker-light snooze-picker light 1440 920"
  "snoozed-dark snoozed dark 1440 920"
  "snoozed-light snoozed light 1440 920"
  "reminder-picker-dark reminder-picker dark 1440 920"
  "reminder-picker-light reminder-picker light 1440 920"
  "no-reply-yet-dark no-reply-yet dark 1440 920"
  "no-reply-yet-light no-reply-yet light 1440 920"
  "reminders-dark reminders dark 1440 920"
  "reminders-light reminders light 1440 920"
  "search-dark search dark 1440 920"
  "search-light search light 1440 920"
  "search-filters-dark search-filters dark 1440 920"
  "search-filters-light search-filters light 1440 920"
  "command-palette-dark command-palette dark 1440 920"
  "command-palette-light command-palette light 1440 920"
  "cheat-sheet-dark cheat-sheet dark 1440 920"
  "cheat-sheet-light cheat-sheet light 1440 920"
  "inbox-dark-1920 inbox dark 1920 1080"
  "inbox-light-1920 inbox light 1920 1080"
  "reader-dark-1920 reader dark 1920 1080"
  "reader-light-1920 reader light 1920 1080"
  "reader-safety-info-dark reader-safety-info dark 1440 920"
  "reader-safety-info-light reader-safety-info light 1440 920"
  "reader-safety-caution-dark reader-safety-caution dark 1440 920"
  "reader-safety-caution-light reader-safety-caution light 1440 920"
  "reader-safety-danger-dark reader-safety-danger dark 1440 920"
  "reader-safety-danger-light reader-safety-danger light 1440 920"
  "reader-safety-dmarc-dark reader-safety-dmarc dark 1440 920"
  "reader-safety-dmarc-light reader-safety-dmarc light 1440 920"
  "reader-attachments-dark reader-attachments dark 1440 920"
  "reader-attachments-light reader-attachments light 1440 920"
  "reader-attachments-dark-720 reader-attachments dark 720 720"
  "reader-download-failed-dark reader-download-failed dark 1440 920"
  "reader-more-to-download-dark reader-more-to-download dark 1440 920"
  "reader-trackers-dark reader-trackers dark 1440 920"
  "reader-trackers-light reader-trackers light 1440 920"
  "settings-accounts-dark settings-accounts dark 820 900"
  "settings-accounts-light settings-accounts light 820 900"
  "settings-accounts-expired-dark settings-accounts-expired dark 820 900"
  "settings-accounts-expired-light settings-accounts-expired light 820 900"
  "settings-accounts-offline-dark settings-accounts-offline dark 820 900"
  "settings-accounts-identities-dark settings-accounts-identities dark 820 900"
  "settings-accounts-identities-light settings-accounts-identities light 820 900"
  "settings-identity-edit-dark settings-identity-edit dark 820 900"
  "settings-identity-edit-light settings-identity-edit light 820 900"
  "settings-identity-add-dark settings-identity-add dark 820 900"
  "settings-identity-add-light settings-identity-add light 820 900"
  "settings-identity-remove-dark settings-identity-remove dark 820 900"
  "settings-identity-remove-light settings-identity-remove light 820 900"
  "settings-identity-hidden-dark settings-identity-hidden dark 820 1100"
  "settings-identity-hidden-light settings-identity-hidden light 820 1100"
  "settings-auto-reply-dark settings-auto-reply dark 820 900"
  "settings-auto-reply-light settings-auto-reply light 820 900"
  "settings-auto-reply-edit-dark settings-auto-reply-edit dark 820 900"
  "settings-auto-reply-edit-light settings-auto-reply-edit light 820 900"
  "settings-appearance-dark settings-appearance dark 820 600"
  "settings-appearance-light settings-appearance light 820 600"
  "settings-mail-dark settings-mail dark 820 900"
  "settings-mail-light settings-mail light 820 900"
  "settings-keyboard-dark settings-keyboard dark 820 900"
  "settings-keyboard-light settings-keyboard light 820 900"
  "settings-privacy-dark settings-privacy dark 820 600"
  "settings-privacy-light settings-privacy light 820 600"
  "settings-privacy-senders-dark settings-privacy-senders dark 820 900"
  "settings-privacy-senders-light settings-privacy-senders light 820 900"
  "settings-sending-dark settings-sending dark 820 600"
  "settings-sending-light settings-sending light 820 600"
  "settings-templates-dark settings-templates dark 820 600"
  "settings-templates-light settings-templates light 820 600"
  "settings-template-edit-dark settings-template-edit dark 820 700"
  "settings-template-edit-light settings-template-edit light 820 700"
  "settings-about-dark settings-about dark 820 900"
  "settings-about-light settings-about light 820 900"
  "unlock-encrypting-dark unlock-encrypting dark 560 460"
  "unlock-encrypting-light unlock-encrypting light 560 460"
  "unlock-keychain-dark unlock-keychain dark 560 460"
  "unlock-unreadable-dark unlock-unreadable dark 560 460"
  "unlock-unreadable-light unlock-unreadable light 560 460"
  "unlock-replaced-dark unlock-replaced dark 560 460"
  "unlock-replaced-light unlock-replaced light 560 460"
  "inbox-dark-150 inbox@150 dark 1280 800"
  "reader-dark-150 reader@150 dark 1280 800"
  "compose-dark-150 compose@150 dark 760 680"
  "onboarding-credentials-dark-150 onboarding-credentials@150 dark 1280 800"
  "command-palette-dark-150 command-palette@150 dark 1280 800"
  "settings-appearance-dark-150 settings-appearance@150 dark 1280 800"
  "inbox-dark-200 inbox@200 dark 1280 800"
  "inbox-compact-dark-200 inbox-compact@200 dark 1280 800"
  "reader-dark-200 reader@200 dark 1280 800"
  "reader-reply-dark-200 reader-reply@200 dark 1280 800"
  "compose-dark-200 compose@200 dark 1280 800"
  "compose-dark-200-small compose@200 dark 760 680"
  "onboarding-provider-dark-200 onboarding-provider@200 dark 1280 800"
  "onboarding-credentials-dark-200 onboarding-credentials@200 dark 1280 800"
  "command-palette-dark-200 command-palette@200 dark 1280 800"
  "search-filters-dark-200 search-filters@200 dark 1280 800"
  "settings-appearance-dark-200 settings-appearance@200 dark 1280 800"
  "settings-accounts-dark-200 settings-accounts@200 dark 1280 800"
)

usage() {
  echo "usage: scripts/capture-release-screenshot.sh OUTPUT_PATH" >&2
  echo "       scripts/capture-release-screenshot.sh --matrix OUTPUT_DIR [STATE...]" >&2
  echo "       scripts/capture-release-screenshot.sh --list" >&2
  exit 1
}

stop_app() {
  if [[ -n "${APP_PID}" ]] && kill -0 "${APP_PID}" 2>/dev/null; then
    kill "${APP_PID}" 2>/dev/null || true
  fi
  if [[ -n "${APP_PID}" ]]; then
    wait "${APP_PID}" 2>/dev/null || true
  fi
  APP_PID=""
}

cleanup() {
  local exit_code=$?

  stop_app

  if [[ -n "${OPENBOX_PID}" ]] && kill -0 "${OPENBOX_PID}" 2>/dev/null; then
    kill "${OPENBOX_PID}" 2>/dev/null || true
  fi
  if [[ -n "${OPENBOX_PID}" ]]; then
    wait "${OPENBOX_PID}" 2>/dev/null || true
  fi

  if [[ "${HARNESS_STARTED}" -eq 1 ]]; then
    "${REPO_ROOT}/scripts/mail-harness.sh" down >/dev/null 2>&1 || true
  fi

  exit "${exit_code}"
}

# The title of the window a fixture view is captured from: the main
# window, the compose window a compose view's draft opens in (titled with
# the draft's subject), the Add Account window, or the Settings window.
window_title_for() {
  case "$1" in
    compose) echo "Re: Q4 roadmap review" ;;
    compose-invalid) echo "Offline search demo" ;;
    compose-invalid-send) echo "Offline search demo" ;;
    compose-no-subject) echo "New Message" ;;
    compose-send-later) echo "Re: Q4 roadmap review" ;;
    compose-reply-to) echo "Your support request" ;;
    compose-recipients) echo "Team offsite" ;;
    compose-templates) echo "New Message" ;;
    account-setup) echo "Add Account" ;;
    settings-*) echo "Settings" ;;
    *) echo "${WINDOW_TITLE}" ;;
  esac
}

# Prints the id of the app's visible window titled $1 (default: the main
# window) once it is mapped, waiting up to 90 seconds; fails if the app
# or the window manager exits first.
wait_for_window() {
  local title="${1:-${WINDOW_TITLE}}"
  local window_id=""
  for _ in $(seq 1 90); do
    if ! kill -0 "${APP_PID}" 2>/dev/null; then
      echo "zmail-app exited before its window appeared" >&2
      cat "${APP_LOG}" >&2
      return 1
    fi
    if ! kill -0 "${OPENBOX_PID}" 2>/dev/null; then
      echo "openbox exited, so no window can be mapped" >&2
      cat "${OPENBOX_LOG}" >&2
      return 1
    fi

    window_id="$(xdotool search --onlyvisible --name "^${title}\$" 2>/dev/null | head -n 1 || true)"
    if [[ -n "${window_id}" ]]; then
      echo "${window_id}"
      return 0
    fi

    sleep 1
  done

  echo "timed out waiting for the ${title} window" >&2
  cat "${APP_LOG}" >&2
  dump_app_state >&2
  return 1
}

# After a window wait times out (#186): every named window, whether or
# not it is viewable, and every thread's stack, to tell a slow cold start
# from a hang or a window that was never mapped (#345). Needs gdb; ptrace
# needs root on most runners.
dump_app_state() {
  local visible
  visible="$(xdotool search --onlyvisible --name . 2>/dev/null || true)"
  echo "--- named windows"
  xdotool search --name . 2>/dev/null | while read -r id; do
    local state="not viewable"
    grep -qx "${id}" <<< "${visible}" && state="viewable"
    echo "${id} (${state}) $(xdotool getwindowname "${id}" 2>/dev/null || true)"
  done
  echo "--- openbox log"
  cat "${OPENBOX_LOG}"
  echo "--- zmail-app threads (pid ${APP_PID})"
  if command -v gdb >/dev/null 2>&1; then
    local gdb=(gdb)
    sudo -n true 2>/dev/null && gdb=(sudo -n gdb)
    timeout 60 "${gdb[@]}" -p "${APP_PID}" -batch -ex 'thread apply all bt' 2>&1 \
      | grep -v '^\[New LWP\|^\[Thread debugging' || true
  else
    for task in /proc/"${APP_PID}"/task/*; do
      echo "${task##*/} $(cat "${task}/comm" 2>/dev/null) $(cat "${task}/wchan" 2>/dev/null)"
    done
  fi
}

start_session() {
  mkdir -p "${LOG_DIR}"
  : > "${APP_LOG}"
  : > "${OPENBOX_LOG}"

  export NO_AT_BRIDGE=1
  export LIBGL_ALWAYS_SOFTWARE=1
  export WINIT_UNIX_BACKEND=x11
  export XDG_SESSION_TYPE=x11
  unset WAYLAND_DISPLAY

  openbox >"${OPENBOX_LOG}" 2>&1 &
  OPENBOX_PID=$!
  wait_for_openbox "${OPENBOX_PID}" "${OPENBOX_LOG}"
}

# Fails if the capture at $1 is one flat colour: a window that is mapped
# but never drew a frame.
check_capture() {
  if [[ "$(identify -format '%k' "$1")" -lt 2 ]]; then
    echo "$1 is blank (one flat colour): the window drew nothing" >&2
    cat "${APP_LOG}" >&2
    return 1
  fi
}

capture_release() {
  local output_path="$1"
  mkdir -p "$(dirname "${output_path}")"
  start_session

  "${REPO_ROOT}/scripts/mail-harness.sh" up
  HARNESS_STARTED=1

  # The password goes in the environment, never on the command line.
  ZMAIL_FIXTURE_SECRET="phase2-password" "${APP_BINARY}" launch-imap-fixture \
    "imap://127.0.0.1:3143" \
    "phase2" \
    "phase2@localhost" \
    >"${APP_LOG}" 2>&1 &
  APP_PID=$!

  local window_id
  window_id="$(wait_for_window)"
  xdotool windowactivate "${window_id}" >/dev/null 2>&1 || true
  sleep 3
  import -window "${window_id}" "${output_path}"
  check_capture "${output_path}"
}

# Captures one matrix state into OUTPUT_DIR/NAME.png.
capture_state() {
  local output_dir="$1" name="$2" view="$3" theme="$4" width="$5" height="$6"
  local pointer_x="${7:-}" pointer_y="${8:-}"
  local output_path="${output_dir}/${name}.png"
  # VIEW@SIZE: the view at a text size.
  local fixture_view="${view%@*}" text_size=()
  if [[ "${view}" == *@* ]]; then
    text_size=("${view##*@}")
  fi

  echo "capturing ${name} (${view}, ${theme}, ${width}x${height})"
  echo "=== ${name}" >> "${APP_LOG}"
  "${APP_BINARY}" launch-ui-fixture "${fixture_view}" "${theme}" "${text_size[@]}" \
    >>"${APP_LOG}" 2>&1 &
  APP_PID=$!

  local window_id
  window_id="$(wait_for_window "$(window_title_for "${fixture_view}")")"
  xdotool windowactivate "${window_id}" >/dev/null 2>&1 || true
  xdotool windowmove "${window_id}" 0 0 >/dev/null 2>&1 || true
  xdotool windowsize "${window_id}" "${width}" "${height}"

  # Wait for the window manager to apply the size, then for GPUI to draw
  # the new frame.
  local actual=""
  for _ in $(seq 1 20); do
    actual="$(xdotool getwindowgeometry "${window_id}" | sed -n 's/^ *Geometry: //p')"
    [[ "${actual}" == "${width}x${height}" ]] && break
    sleep 0.5
  done
  if [[ "${actual}" != "${width}x${height}" ]]; then
    echo "the ${name} window is ${actual}, not ${width}x${height}" >&2
    return 1
  fi
  if [[ -n "${pointer_x}" ]]; then
    xdotool mousemove --window "${window_id}" "${pointer_x}" "${pointer_y}"
  fi
  sleep 3

  import -window "${window_id}" "${output_path}"
  check_capture "${output_path}"
  if [[ -n "${pointer_x}" ]]; then
    # Park the pointer so it does not hover the next state.
    xdotool mousemove 2500 1400
  fi
  stop_app
  # Let the window unmap so the next state cannot find this one.
  sleep 1
}

capture_matrix() {
  local output_dir="$1"
  shift
  mkdir -p "${output_dir}"
  start_session

  local entry name selected
  local captured=0
  for entry in "${MATRIX[@]}"; do
    read -r name _ <<< "${entry}"
    if [[ $# -gt 0 ]]; then
      selected=0
      for wanted in "$@"; do
        [[ "${wanted}" == "${name}" ]] && selected=1
      done
      [[ "${selected}" -eq 1 ]] || continue
    fi
    # shellcheck disable=SC2086 # Split the entry into its fields.
    capture_state "${output_dir}" ${entry}
    captured=$((captured + 1))
  done

  if [[ "${captured}" -eq 0 ]]; then
    echo "no matrix state matched: $*" >&2
    return 1
  fi
  echo "captured ${captured} screenshot(s) in ${output_dir}"
}

case "${1:-}" in
  --list)
    for entry in "${MATRIX[@]}"; do
      echo "${entry%% *}"
    done
    exit 0
    ;;
  --matrix)
    [[ $# -ge 2 ]] || usage
    ;;
  "" | -*)
    usage
    ;;
  *)
    [[ $# -eq 1 ]] || usage
    ;;
esac

trap cleanup EXIT

if [[ ! -x "${APP_BINARY}" ]]; then
  echo "expected a zmail-app binary at ${APP_BINARY}" >&2
  exit 1
fi

if [[ "$1" == "--matrix" ]]; then
  shift
  capture_matrix "$@"
else
  capture_release "$1"
fi
