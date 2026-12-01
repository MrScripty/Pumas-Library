# Locations shared by the oracle scripts; source it from a script in this directory.
#   PUMAS_ROOT      launcher root holding shared-resources/models and the runtimes
#                   (default: this checkout)
#   ORACLE_RESULTS  where references, subjects and comparisons are written
#                   (default: ../results)
#   ORACLE_WORK     scratch for the oracle venv, Prism's config view and derived
#                   GGUFs (default: launcher-data/tmp/rerank-oracle, git-ignored)
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PUMAS_ROOT=${PUMAS_ROOT:-$(cd "$HERE/../../../../.." && pwd)}
MODELS="$PUMAS_ROOT/shared-resources/models"
ORACLE_RESULTS=${ORACLE_RESULTS:-$(cd "$HERE/.." && pwd)/results}
ORACLE_WORK=${ORACLE_WORK:-$PUMAS_ROOT/launcher-data/tmp/rerank-oracle}
export PUMAS_ROOT ORACLE_RESULTS ORACLE_WORK
mkdir -p "$ORACLE_RESULTS" "$ORACLE_WORK"
