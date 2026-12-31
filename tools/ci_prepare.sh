#!/usr/bin/env bash
# Give a CI job its own build and runtime caches, and record the property seed.
set -euo pipefail
if [[ "$(uname -s)" == Darwin ]]; then
  # Spotlight otherwise indexes the checkout and every build output, which can
  # occupy most of a hosted machine's cores while the tests run.
  sudo mdutil -a -i off
fi
reports="${RUNNER_TEMP:?}/tekai-ci-reports"
caches="$RUNNER_TEMP/tekai-ci-cache"
mkdir -p "$reports"
seed="$(SEED_MATERIAL="${GITHUB_SHA:?}-${CI_TARGET_ARCH:-${RUNNER_ARCH:?}}-debug" python3 -c 'import hashlib, os; print(int.from_bytes(hashlib.sha256(os.environ["SEED_MATERIAL"].encode()).digest()[:8], "big"))')"
# An archive built on another runner is unpacked at this same target path, so
# the executable paths compiled into the integration tests stay valid.
printf '%s\n' \
  "CI_REPORT_DIR=$reports" \
  "CARGO_TARGET_DIR=$RUNNER_TEMP/tekai-ci/target" \
  "TEKAI_FORMAT_CACHE=$caches/formats" \
  "TEKAI_AUX_CACHE=$caches/aux" \
  "TEKAI_BIBTEX_CACHE=$caches/bibtex" \
  "TEKAI_ENGINE_CACHE=$caches/engine" \
  "PROPTEST_RNG_SEED=$seed" >> "${GITHUB_ENV:?}"
printf 'PROPTEST_RNG_SEED=%s\nPROPTEST_CASES=%s\nRUST_TOOLCHAIN=%s\n' \
  "$seed" "${PROPTEST_CASES:-default}" "${RUST_TOOLCHAIN:?}" | tee "$reports/property-config.txt"
