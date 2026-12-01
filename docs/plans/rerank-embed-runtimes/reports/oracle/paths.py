"""Locations shared by the oracle scripts (see paths.sh for the variables)."""

import os
from pathlib import Path

HERE = Path(__file__).resolve().parent
PUMAS_ROOT = Path(os.environ.get("PUMAS_ROOT") or HERE.parents[4])
MODELS = PUMAS_ROOT / "shared-resources" / "models"
RESULTS = Path(os.environ.get("ORACLE_RESULTS") or HERE.parent / "results")
WORK = Path(os.environ.get("ORACLE_WORK") or PUMAS_ROOT / "launcher-data" / "tmp" / "rerank-oracle")
# The llama.cpp and Torch builds the acceptance run used; name others explicitly.
LLAMA_SERVER = Path(
    os.environ.get("ORACLE_LLAMA_SERVER")
    or PUMAS_ROOT / "llama-cpp-versions" / "b12099+cuda-12" / "llama-b12099" / "llama-server"
)
TORCH_PYTHON = Path(
    os.environ.get("ORACLE_TORCH_PYTHON")
    or PUMAS_ROOT / "torch-versions" / "v2.15.0" / "venv" / "bin" / "python"
)
