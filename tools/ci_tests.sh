#!/usr/bin/env bash
# Run one part of the test suite. Every test belongs to exactly one part:
#   unit           library and binary unit tests
#   bundled        the suites that show Tekai needs no TeX installation, and the
#                  engine crate's integration tests. Fails if it finds TeX, or if
#                  a test skips itself for lack of a program.
#   installed-tex  all other integration tests, including any new target
# Remaining arguments tell nextest where the tests are (a build or an archive).
set -euo pipefail
suite="${1:?suite}"; shift
reports="${CI_REPORT_DIR:?}"
real_tex='(binary(cli_texmf) & test(=real_tex_installation_agrees_on_shared_paths_and_compiles_ctan_package))'
bundled="(package(tekai-engine) + binary(cli_self_contained) + (binary(cli_texmf) - $real_tex))"
# Tests that must have executed, as minimum:name-prefix. A renamed or undiscovered
# test must not silently become a green run.
required=()

case "$suite" in
  unit) options=() ;;
  bundled)
    for program in pdflatex kpsewhich; do
      if command -v "$program"; then
        echo "The bundled suite must run without installed TeX" >&2
        exit 1
      fi
    done
    # Ordinary local runs ignore the large papers. CI includes them, but not
    # the ignored test that downloads from the live CTAN mirrors.
    options=(--run-ignored all -E "$bundled - test(=install_real_ctan_package_then_build_offline)")
    required=(
      '1:tekai::cli_self_contained bundled_runtime_builds_large_papers_without_external_tools'
      '2:tekai-engine::standalone_cli '
    )
    ;;
  installed-tex)
    kpsewhich --version
    pdflatex --version
    mktexlsr --version
    test -n "$(kpsewhich --progname=pdflatex xspace.sty)"
    gs --version
    pdftotext -v
    export TEKAI_REQUIRE_SYSTEM_TEX=1
    # The watch tests change files while TeX is busy. These builds optimize the
    # engine, so give it four times the work to keep the same margin.
    export TEKAI_TEST_STALL_STEPS=2400000
    options=(-E "all() - $bundled")
    required=('1:tekai::cli_texmf real_tex_installation_agrees_on_shared_paths_and_compiles_ctan_package')
    ;;
  *) echo "unknown suite: $suite" >&2; exit 2 ;;
esac

# The ${a[@]+...} form is for macOS's bash 3.2, where an empty array is unset.
status=0
cargo nextest run "$@" --profile ci ${options[@]+"${options[@]}"} 2>&1 |
  tee "$reports/$suite-tests.log" || status=$?
cp target/nextest/ci/junit.xml "$reports/$suite-tests.xml"
python3 - "$suite" "$reports/$suite-tests.xml" ${required[@]+"${required[@]}"} <<'PY'
import sys
import xml.etree.ElementTree as ET
suite, report, *required = sys.argv[1:]
cases = list(ET.parse(report).iter("testcase"))
names = [f'{case.get("classname")} {case.get("name")}' for case in cases]
for item in required:
    count, _, prefix = item.partition(":")
    found = sum(name.startswith(prefix) for name in names)
    if found < int(count):
        sys.exit(f"Required tests: expected at least {count} matching {prefix!r}, ran {found}")
notices = sorted({
    f'{case.get("name")}: {line.strip()}'
    for case in cases for stream in case if stream.tag in ("system-out", "system-err")
    for line in (stream.text or "").splitlines() if line.startswith("skipping ")
})
print(f"{len(cases)} tests ran. {len(notices)} returned early for a missing optional program.")
print("\n".join(notices))
if notices and suite == "bundled":
    sys.exit("The bundled suites must not depend on an installed program")
PY
exit "$status"
