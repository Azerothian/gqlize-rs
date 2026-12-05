"""Compare two runner outputs (JSON lines) as a markdown table, and check
that both gave the same first response for every query."""
import json, sys

def load(p):
    return {r["name"]: r for r in map(json.loads, open(p))}

js, rs = load(sys.argv[1]), load(sys.argv[2])
dialect = next(iter(js.values()))["dialect"]
print(f"### {dialect}\n")
print("| query | js ops/s | rs ops/s | speed-up | js p50 / p99 (ms) | rs p50 / p99 (ms) | js ops/s x16 | rs ops/s x16 | speed-up x16 | errors x16 (js / rs) | same response |")
print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |")
ratio = lambda a, b: f"{a / b:.1f}x" if b else "n/a"
ms = lambda us: f"{us / 1000:.2f}"
for name, j in js.items():
    r = rs[name]
    same = "yes" if j["first"] == r["first"] else "**no**"
    print(f"| {name} | {j['seq']['ops']:.0f} | {r['seq']['ops']:.0f} | {r['seq']['ops'] / j['seq']['ops']:.1f}x"
          f" | {ms(j['seq']['p50_us'])} / {ms(j['seq']['p99_us'])} | {ms(r['seq']['p50_us'])} / {ms(r['seq']['p99_us'])}"
          f" | {j['conc']['ops']:.0f} | {r['conc']['ops']:.0f} | {ratio(r['conc']['ops'], j['conc']['ops'])} | {j['conc']['errors']} / {r['conc']['errors']} | {same} |")
    if j["first"] != r["first"]:
        print(f"\n<!-- {name}\njs: {json.dumps(j['first'])[:400]}\nrs: {json.dumps(r['first'])[:400]}\n-->", file=sys.stderr)
    for side, x in (("js", j), ("rs", r)):
        if x["conc"].get("sample"):
            print(f"{name} ({side}) x16 error: {x['conc']['sample']}", file=sys.stderr)
