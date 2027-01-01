#!/bin/sh
# Says whether the files of src/os and its workflows that changed since BASE can
# affect an image, a runtime or the lab. Other changes to Canaveral do not count.
# Usage: image-scope.sh BASE
# Anything that is not known to be harmless counts.
set -eu
changed=$(git -c core.quotePath=false diff --name-only --no-renames "$1" HEAD)
image=false
while IFS= read -r path; do
  case $path in
    '') ;;
    # Git quotes a name with a tab or a quote in it.
    '"'*) image=true ;;
    src/os/docs/* | src/os/.gitignore | src/os/tools/*.test.mjs | src/os/tools/ci/snapshot-age.mjs) ;;
    src/os/*/*) image=true ;;
    src/os/*.md) ;;
    src/core/compute/backends/container/runtime-pins.json) image=true ;;
    src/os/* | .github/workflows/os.yaml | .github/workflows/os-*) image=true ;;
  esac
done <<EOF
$changed
EOF
echo "image=$image"
