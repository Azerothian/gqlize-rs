"""Compare runner outputs (JSON lines: gqlize first, then each gqlize-rs run)
as markdown tables, and check that every run gave the same first response for
every query."""
import json, sys

def load(p):
    return {r["name"]: r for r in map(json.loads, open(p))}

js = load(sys.argv[1])
runs = [load(p) for p in sys.argv[2:]]
names = [next(iter(r.values()))["impl"].removeprefix("gqlize-rs/") for r in runs]
dialect = next(iter(js.values()))["dialect"]
ms = lambda us: f"{us / 1000:.2f}"
x = lambda a, b: f"{a / b:.1f}x" if b else "n/a"

for mode, title in (("seq", "one at a time"), ("conc", "16 in flight")):
    print(f"### {dialect}: {title} (ops/s, speed-up over js)\n")
    print("| query | js | " + " | ".join(names) + " |")
    print("| --- | ---: | " + " | ".join("---:" for _ in names) + " |")
    for name, j in js.items():
        cells = [f"{r[name][mode]['ops']:.0f} ({x(r[name][mode]['ops'], j[mode]['ops'])})" for r in runs]
        print(f"| {name} | {j[mode]['ops']:.0f} | " + " | ".join(cells) + " |")
    print()

print(f"### {dialect}: latency one at a time (p50 / p99 ms)\n")
print("| query | js | " + " | ".join(names) + " |")
print("| --- | ---: | " + " | ".join("---:" for _ in names) + " |")
for name, j in js.items():
    cells = [f"{ms(r[name]['seq']['p50_us'])} / {ms(r[name]['seq']['p99_us'])}" for r in runs]
    print(f"| {name} | {ms(j['seq']['p50_us'])} / {ms(j['seq']['p99_us'])} | " + " | ".join(cells) + " |")
print()

diff, errors = [], []
for name, j in js.items():
    for n, r in zip(names, runs):
        if r[name]["first"] != j["first"]:
            diff.append(f"{name} ({n})")
            print(f"<!-- {name} ({n})\njs: {json.dumps(j['first'])[:400]}\nrs: {json.dumps(r[name]['first'])[:400]}\n-->", file=sys.stderr)
        if r[name]["conc"].get("errors"):
            errors.append(f"{name} ({n}): {r[name]['conc']['errors']} ({r[name]['conc'].get('sample')})")
    if j["conc"].get("errors"):
        errors.append(f"{name} (js): {j['conc']['errors']} ({j['conc'].get('sample')})")
print("Same first response as gqlize for every query and run: " + ("yes" if not diff else "**no**: " + ", ".join(diff)))
if errors:
    print("\nFailed requests with 16 in flight: " + "; ".join(errors))
