#!/usr/bin/env bash
# Install BasicTeX, Ghostscript and Poppler without holding up a build.
#   start prepare|install begin in the background and return at once.
#                         `prepare` installs everything except TeX itself.
#   wait                  join it, and fail if it failed
#   install               install in the foreground
set -euo pipefail
state="${RUNNER_TEMP:?}/tekai-tex-tools"

prepare_tools() {
  brew install ghostscript poppler
  brew fetch --cask basictex
}

install_tools() {
  local pdf_tools=''
  if [[ "${RUNNER_ARCH:?}" == X64 ]]; then
    bash "$(dirname "$0")/ci_intel_pdf_tools.sh" --with-ghostscript &
    pdf_tools=$!
  else
    brew install ghostscript poppler
  fi
  brew install --cask basictex
  if [[ -n "$pdf_tools" ]]; then wait "$pdf_tools"; fi
  echo /Library/TeX/texbin >> "${GITHUB_PATH:?}"
}

case "${1:-}" in
  start)
    [[ "${2:-}" == prepare || "${2:-}" == install ]]
    mkdir "$state"
    touch "$state/path"
    # GITHUB_PATH belongs to the current step, which ends before this does.
    GITHUB_PATH="$state/path" nohup bash "$0" record "$2" > "$state/log" 2>&1 < /dev/null &
    ;;
  record)
    status=0
    # A separate shell keeps `set -e` active inside the installation.
    bash "$0" "$2" || status=$?
    echo "$status" > "$state/status.partial"
    mv "$state/status.partial" "$state/status"
    ;;
  wait)
    for ((i = 0; i < 600; i++)); do
      [[ -f "$state/status" ]] && break
      sleep 1
    done
    cat "$state/log"
    [[ "$(cat "$state/status")" == 0 ]]
    cat "$state/path" >> "${GITHUB_PATH:?}"
    ;;
  prepare) prepare_tools ;;
  install) install_tools ;;
  *) echo "usage: $0 start prepare|install | wait | install" >&2; exit 2 ;;
esac
