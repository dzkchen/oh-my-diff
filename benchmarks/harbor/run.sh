#!/bin/sh
set -eu
usage="usage: run.sh ARM JOB_NAME [harbor run options]  (ARM: oracle, nop, codex, omd-full or omd-core)"
here=$(cd "$(dirname "$0")" && pwd)
arm=${1:?$usage}
job=${2:?$usage}
shift 2
case $arm in
  oracle|nop|codex|omd-full) dataset=full ;;
  omd-core) dataset=subset ;;
  *) echo "run.sh: $usage" >&2; exit 2 ;;
esac
dataset=${OMD_BENCH_TASKS:-$dataset}
[ -f "$here/jobs/dataset-$dataset.yaml" ] || { echo "run.sh: OMD_BENCH_TASKS must be full, subset or smoke" >&2; exit 2; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 -I - "$here/jobs/$arm.yaml" "$work/arm.yaml" <<'PY'
import os
import string
import sys

try:
    text = string.Template(open(sys.argv[1]).read()).substitute(os.environ)
except KeyError as error:
    sys.exit(f"run.sh: set {error.args[0]} before running this arm")
open(sys.argv[2], "w").write(text)
PY
PYTHONPATH=$here${PYTHONPATH:+:$PYTHONPATH} harbor run \
  -c "$here/jobs/base.yaml" -c "$here/jobs/dataset-$dataset.yaml" -c "$work/arm.yaml" \
  --job-name "$job" --jobs-dir "${OMD_BENCH_JOBS_DIR:-jobs}" "$@"
