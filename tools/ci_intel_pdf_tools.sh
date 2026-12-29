#!/usr/bin/env bash
# Use prebuilt osx-64 packages. Homebrew compiles these from source on Intel,
# exhausting both the dependency step and the whole native CI job.
set -euo pipefail
[[ "${RUNNER_ARCH:?}" == X64 && "$(uname -s)" == Darwin ]]
work="$(mktemp -d "${RUNNER_TEMP:?}/tekai-pdf-tools.XXXXXX")"
cd "$work"
curl --fail --silent --show-error --location --proto '=https' --retry 3 \
  --connect-timeout 15 --max-time 90 --output micromamba \
  https://github.com/mamba-org/micromamba-releases/releases/download/2.10.0-1/micromamba-osx-64
echo '0d6a447ffb45a422089b10da0ee284a975e3c511e8445d561ce527626c542324  micromamba' | shasum -a 256 -c -
chmod 700 micromamba

packages=(poppler)
programs=(pdftotext pdftoppm pdfinfo pdffonts pdfimages)
if [[ "${1:-}" == --with-ghostscript ]]; then
  packages+=(ghostscript)
  programs+=(gs)
fi
MAMBA_ROOT_PREFIX="$work/root" ./micromamba create --yes --no-rc \
  --prefix "$work/env" --override-channels -c conda-forge "${packages[@]}"

# Do not shadow the runner's Python, compilers, or system utilities.
mkdir bin
for program in "${programs[@]}"; do
  test -x "env/bin/$program"
  ln -s "$work/env/bin/$program" "bin/$program"
done
if [[ "${1:-}" == --with-ghostscript ]]; then
  bin/gs --version
fi
bin/pdftotext -v
echo "$work/bin" >> "${GITHUB_PATH:?}"
