"""Write the ranking-head script's contract JSON from a library model's recorded declarations.

Usage: make_contract.py <metadata.json> <out.json> [--true-only]
"""

import json
import sys

meta = json.load(open(sys.argv[1]))
st = meta["sentence_transformers"]
score = st["logit_score"]
true_only = "--true-only" in sys.argv
contract = {
    "true_token_id": score["true_token_id"],
    "true_token": score["true_token"],
    "false_token_id": None if true_only else score.get("false_token_id"),
    "false_token": None if true_only else score.get("false_token"),
    "chat_template": st["chat_template"],
    "chat_template_options": st.get("chat_template_options") or {},
    "special_tokens": st.get("special_tokens") or {},
}
json.dump(contract, open(sys.argv[2], "w"))
print({k: v for k, v in contract.items() if k != "chat_template"})
