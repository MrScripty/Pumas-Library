"""Cross-runtime oracle for the rerank and embedding acceptance claims.

``reference`` scores the fixed inputs with sentence-transformers on a local
package (the independent oracle). ``pumas`` serves a library model through the
attached Pumas owner, runs the same inputs through ``/v1/model-operations`` and
always unserves it. ``compare`` reports the agreement in logit space (rerank)
or cosine (embeddings).
"""

import argparse
import json
import math
import sys
import time

RERANK_SETS = [
    {
        "query": "What is the boiling point of water at sea level?",
        "documents": [
            "Water boils at 100 degrees Celsius (212 °F) at standard atmospheric pressure.",
            "At sea level, pure water reaches its boiling point at 100 °C.",
            "The boiling point of water drops at higher altitudes because the air pressure is lower.",
            "Mount Everest is the highest mountain above sea level.",
            "Paris is the capital and most populous city of France.",
            "Photosynthesis converts light energy into chemical energy in plants.",
            "The Great Wall of China stretches across northern China.",
            "Python is a popular programming language.",
        ],
    },
    {
        "query": "Which planet is known as the Red Planet?",
        "documents": [
            "Mars is often called the Red Planet because of iron oxide on its surface.",
            "Jupiter is the largest planet in the Solar System.",
            "The reddish colour of Mars comes from rust-like dust.",
            "Venus is the hottest planet because of its thick atmosphere.",
            "Bananas are rich in potassium.",
            "The Moon orbits the Earth roughly every 27 days.",
        ],
    },
    # zerank-2's model-card example.
    {"query": "What is 2+2?", "documents": ["4", "The answer is definitely 1 million"]},
    # Prism's model-card example.
    {
        "query": "What is the capital of China?",
        "documents": [
            "The capital of China is Beijing.",
            "Gravity is a force that attracts two bodies towards each other.",
        ],
    },
]

EMBED_TEXTS = [
    "What is the boiling point of water at sea level?",
    "Water boils at 100 degrees Celsius at standard atmospheric pressure.",
    "Mars is often called the Red Planet because of iron oxide on its surface.",
    "Der Eiffelturm steht in Paris und wurde 1889 eröffnet.",
    "人工知能は多くの産業を変えつつある。",
    "A long passage: "
    + " ".join(
        f"Sentence {i} describes how rerankers and embedders are evaluated across runtimes."
        for i in range(40)
    ),
]


def reference(args):
    import torch
    from sentence_transformers import CrossEncoder, SentenceTransformer

    dtype = getattr(torch, args.dtype)
    if args.kind == "rerank":
        model = CrossEncoder(
            args.model_dir,
            device="cuda",
            model_kwargs={"torch_dtype": dtype},
            local_files_only=True,
        )
        if args.true_only:
            # zerank-2's contract form: the true token's logit alone.
            model[1].false_token_id = None
        sets = []
        for item in RERANK_SETS:
            pairs = [(item["query"], doc) for doc in item["documents"]]
            scores = model.predict(
                pairs, activation_fn=torch.nn.Identity(), batch_size=1, convert_to_numpy=True
            )
            sets.append([float(s) for s in scores])
        result = {"kind": "rerank", "scale": "logit", "sets": sets}
    else:
        model = SentenceTransformer(
            args.model_dir,
            device="cuda",
            model_kwargs={"torch_dtype": dtype},
            local_files_only=True,
        )
        vectors = model.encode(EMBED_TEXTS, batch_size=1, convert_to_numpy=True)
        result = {"kind": "embed", "vectors": [[float(x) for x in v] for v in vectors]}
    result["oracle"] = {
        "library": "sentence-transformers",
        "model_dir": args.model_dir,
        "dtype": args.dtype,
        "true_only": bool(getattr(args, "true_only", False)),
    }
    json.dump(result, open(args.out, "w"))
    print(f"reference written: {args.out}")


def pumas(args):
    sys.path.insert(0, __file__.rsplit("/", 1)[0])
    import rpc

    config = {
        "provider": args.provider,
        "profile_id": args.profile_id,
        "device_mode": args.device_mode,
        "keep_loaded": False,
    }
    request = {"model_id": args.model_id, "config": config}
    record = dict(request)
    started = time.time()
    try:
        if args.launch_profile:
            record["launch"] = rpc.call(
                "launch_runtime_profile", {"profile_id": args.profile_id}, timeout=1800
            )
        validation = rpc.call("validate_model_serving_config", {"request": request})
        record["validation"] = validation
        if not validation.get("valid"):
            print(json.dumps(validation, indent=1))
            sys.exit(f"refused by validation: {args.model_id}")
        served = rpc.call("serve_model", {"request": request}, timeout=1800)
        record["serve"] = served
        if not served.get("loaded"):
            print(json.dumps(served, indent=1))
            sys.exit("serve failed")
        status, listing = rpc.http("GET", "/v1/served-models")
        entry = next(m for m in listing["models"] if m["model_id"] == args.model_id)
        record["served_entry"] = entry
        record["load_seconds"] = round(time.time() - started, 1)
        alias, profile = entry["model"], entry["profile"]
        if args.kind == "rerank":
            sets = []
            for n, item in enumerate(RERANK_SETS):
                status, body = rpc.http(
                    "POST",
                    "/v1/model-operations",
                    {
                        "contract_version": 1,
                        "request_id": f"oracle:{n}",
                        "model": alias,
                        "profile": profile,
                        "input": {
                            "kind": "rerank",
                            "query": item["query"],
                            "documents": item["documents"],
                        },
                        "output": "relevance_scores",
                    },
                )
                if status != 200:
                    sys.exit(f"rerank failed {status}: {json.dumps(body)}")
                scores = [None] * len(item["documents"])
                for r in body["result"]["results"]:
                    scores[r["index"]] = r["relevance_score"]
                sets.append(scores)
            record.update(kind="rerank", sets=sets)
        else:
            status, body = rpc.http(
                "POST",
                "/v1/model-operations",
                {
                    "contract_version": 1,
                    "request_id": "oracle:embed",
                    "model": alias,
                    "profile": profile,
                    "input": {"kind": "text_batch", "texts": EMBED_TEXTS},
                    "output": "embeddings_float32",
                },
            )
            if status != 200:
                sys.exit(f"embed failed {status}: {json.dumps(body)}")
            record.update(kind="embed", vectors=body["result"]["vectors"])
    finally:
        for key, method, params in (
            (
                "unserve",
                "unserve_model",
                {
                    "request": {
                        "model_id": args.model_id,
                        "provider": args.provider,
                        "profile_id": args.profile_id,
                    }
                },
            ),
            ("stop", "stop_runtime_profile", {"profile_id": args.profile_id}),
        ):
            try:
                record[key] = rpc.call(method, params)
            except Exception as error:  # record and keep cleaning up
                record[key] = {"error": str(error)}
        json.dump(record, open(args.out, "w"), indent=1)
    print(f"subject written: {args.out}")


def to_logit(score, scale):
    if scale == "logit":
        return score
    p = min(max(score, 1e-30), 1 - 1e-7)
    # "sigmoid4": a one-token derived head serves sigmoid(l_true / 4).
    return math.log(p / (1 - p)) * (4 if scale == "sigmoid4" else 1)


def order(values):
    return sorted(range(len(values)), key=lambda i: -values[i])


def check_complete(ref, sub):
    """Refuse to compare unless both sides cover every case with matching shapes,
    so a partial subject cannot report agreement on a subset."""
    if ref.get("kind") != sub.get("kind"):
        sys.exit(f"kind mismatch: reference {ref.get('kind')!r}, subject {sub.get('kind')!r}")
    if ref["kind"] == "rerank":
        expected = [len(item["documents"]) for item in RERANK_SETS]
        for side, data in (("reference", ref), ("subject", sub)):
            got = [len(scores) for scores in data.get("sets") or []]
            if got != expected:
                sys.exit(f"{side} has documents per set {got}, expected {expected}")
            if any(not isinstance(x, (int, float)) for s in data["sets"] for x in s):
                sys.exit(f"{side} has a missing or non-numeric score")
    else:
        for side, data in (("reference", ref), ("subject", sub)):
            vectors = data.get("vectors") or []
            if len(vectors) != len(EMBED_TEXTS):
                sys.exit(f"{side} has {len(vectors)} vectors, expected {len(EMBED_TEXTS)}")
        dims = {len(v) for v in ref["vectors"]} | {len(v) for v in sub["vectors"]}
        if len(dims) != 1:
            sys.exit(f"vector dimensions differ: {sorted(dims)}")


def compare(args):
    ref = json.load(open(args.ref))
    sub = json.load(open(args.subject))
    check_complete(ref, sub)
    report = {"ref": args.ref, "subject": args.subject}
    if ref["kind"] == "rerank":
        per_set = []
        for n, (r, s) in enumerate(zip(ref["sets"], sub["sets"])):
            s_logit = [to_logit(x, args.scale) for x in s]
            diffs = [abs(a - b) for a, b in zip(r, s_logit)]
            # Pairs the subject orders opposite to the reference, with the
            # reference's gap: a gap within tolerance is a near-tie.
            inversions = [
                {"docs": [i, j], "reference_gap": round(r[i] - r[j], 3)}
                for i in range(len(r))
                for j in range(len(r))
                if r[i] > r[j] and s_logit[i] < s_logit[j]
            ]
            per_set.append(
                {
                    "query": RERANK_SETS[n]["query"],
                    "reference": [round(x, 3) for x in r],
                    "subject_raw": [round(x, 6) for x in s],
                    "subject_logit": [round(x, 3) for x in s_logit],
                    "max_abs_logit_diff": round(max(diffs), 3),
                    "same_order": order(r) == order(s_logit),
                    "inversions": inversions,
                    "reference_order": order(r),
                    "subject_order": order(s_logit),
                }
            )
        report["sets"] = per_set
        report["max_abs_logit_diff"] = max(p["max_abs_logit_diff"] for p in per_set)
        report["all_same_order"] = all(p["same_order"] for p in per_set)
        report["max_inverted_reference_gap"] = max(
            [inv["reference_gap"] for p in per_set for inv in p["inversions"]] or [0.0]
        )
    else:
        cosines = []
        for a, b in zip(ref["vectors"], sub["vectors"]):
            dot = sum(x * y for x, y in zip(a, b))
            na = math.sqrt(sum(x * x for x in a))
            nb = math.sqrt(sum(y * y for y in b))
            cosines.append(round(dot / (na * nb), 5))
        report["dimensions"] = [len(ref["vectors"][0]), len(sub["vectors"][0])]
        report["cosines"] = cosines
        report["min_cosine"] = min(cosines)
    json.dump(report, open(args.out, "w"), indent=1)
    summary = {k: v for k, v in report.items() if k not in ("sets",)}
    print(json.dumps(summary))
    if ref["kind"] == "rerank":
        for p in report["sets"]:
            print(
                p["query"][:40],
                "| ref",
                p["reference"],
                "| sub",
                p["subject_logit"],
                "| same order",
                p["same_order"],
            )


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("reference")
    r.add_argument("--kind", choices=["rerank", "embed"], required=True)
    r.add_argument("--model-dir", required=True)
    r.add_argument("--out", required=True)
    r.add_argument("--dtype", default="float32")
    r.add_argument("--true-only", action="store_true")
    p = sub.add_parser("pumas")
    p.add_argument("--kind", choices=["rerank", "embed"], required=True)
    p.add_argument("--model-id", required=True)
    p.add_argument("--provider", required=True)
    p.add_argument("--profile-id", required=True)
    p.add_argument("--device-mode", default="gpu")
    p.add_argument("--launch-profile", action="store_true")
    p.add_argument("--out", required=True)
    c = sub.add_parser("compare")
    c.add_argument("--ref", required=True)
    c.add_argument("--subject", required=True)
    c.add_argument("--scale", choices=["logit", "sigmoid", "sigmoid4"], default="logit")
    c.add_argument("--out", required=True)
    args = parser.parse_args()
    {"reference": reference, "pumas": pumas, "compare": compare}[args.cmd](args)


if __name__ == "__main__":
    main()
