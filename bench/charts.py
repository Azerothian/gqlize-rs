"""Charts for the README from bench/run.sh's results: per database setup, the
speed-up over gqlize one request at a time and with 16 in flight, and each
run's peak memory, as SVG (a light and a dark variant).

    python3 bench/charts.py bench/results docs/bench

Reads <setup>-js.jsonl and <setup>-rs-<adapter>.jsonl for each setup found,
writes <setup>-light.svg / <setup>-dark.svg, and prints the README's tables.
"""
import json
import os
import sys
from html import escape

ADAPTERS = [
    ("seaorm-entities", "gqlize-rs · SeaORM entities"),
    ("seaorm", "gqlize-rs · SeaORM"),
    ("diesel", "gqlize-rs · Diesel"),
]
SETUPS = [
    ("sqlite", "SQLite (a WAL file on tmpfs, pool of 10)"),
    ("postgres", "Postgres (pool of 10)"),
    ("postgres-replicas", "Postgres, reads on 2 synchronous replicas"),
]
# the reference palette's first three categorical slots (validated all-pairs
# in both modes), and a neutral for gqlize, the baseline
THEMES = {
    "light": {
        "surface": "#ffffff", "ink": "#191919", "ink2": "#666666",
        "grid": "#e7e7e7", "axis": "#c2c2c2",
        "series": ["#257de0", "#f47230", "#00b894"], "js": "#a3a3a3",
    },
    "dark": {
        "surface": "#191919", "ink": "#efefef", "ink2": "#9c9c9c",
        "grid": "#303030", "axis": "#474747",
        "series": ["#338ced", "#e76624", "#00a888"], "js": "#6e6e6e",
    },
}
FONT = 'system-ui, -apple-system, "Segoe UI", sans-serif'
WIDTH = 880
LABEL_W = 190  # query names
RIGHT = 70     # room for tip labels
BAR, GAP, ROW_GAP = 9, 2, 16


def load(path):
    with open(path) as f:
        return {r["name"]: r for r in map(json.loads, f)}


def nice_max(v):
    for c in sorted(s * m for s in (1, 2, 2.5, 5) for m in (1, 10, 100, 1000, 10000)):
        if c >= v:
            return c
    return v


def ticks(top, n=5):
    step = top / n
    return [i * step for i in range(n + 1)]


def fmt(v):
    return f"{v:.0f}" if v >= 10 else f"{v:.1f}".rstrip("0").rstrip(".")


def bar_path(x0, y, w, h, r=4):
    """A bar from the baseline x0, square there, 4px rounded at its end."""
    r = min(r, w / 2, h / 2)
    if w <= 0:
        return ""
    return (f"M{x0:.1f},{y:.1f}h{w - r:.1f}a{r},{r} 0 0 1 {r},{r}v{h - 2 * r:.1f}"
            f"a{r},{r} 0 0 1 -{r},{r}h-{w - r:.1f}z")


def panel(out, y, title, subtitle, names, series, unit, t, baseline=None):
    """One horizontal grouped-bar panel. `series`: [(label, color, values by
    query)]; returns the y below it."""
    out.append(f'<text x="0" y="{y + 14}" font-size="15" font-weight="600" fill="{t["ink"]}">{escape(title)}</text>')
    out.append(f'<text x="0" y="{y + 32}" font-size="12" fill="{t["ink2"]}">{escape(subtitle)}</text>')
    y += 64
    plot_w = WIDTH - LABEL_W - RIGHT
    top = nice_max(max(max(v for v in s[2] if v is not None) for s in series) * 1.02)
    if baseline:
        top = max(top, nice_max(baseline * 1.2))
    sx = lambda v: LABEL_W + v / top * plot_w
    group_h = len(series) * BAR + (len(series) - 1) * GAP
    plot_h = len(names) * (group_h + ROW_GAP)
    for tv in ticks(top):
        x = sx(tv)
        out.append(f'<line x1="{x:.1f}" y1="{y}" x2="{x:.1f}" y2="{y + plot_h}" stroke="{t["grid"]}" stroke-width="1"/>')
        out.append(f'<text x="{x:.1f}" y="{y + plot_h + 16}" font-size="11" fill="{t["ink2"]}" text-anchor="middle" style="font-variant-numeric: tabular-nums">{fmt(tv)}{escape(unit)}</text>')
    out.append(f'<line x1="{LABEL_W}" y1="{y}" x2="{LABEL_W}" y2="{y + plot_h}" stroke="{t["axis"]}" stroke-width="1"/>')
    if baseline:
        x = sx(baseline)
        out.append(f'<line x1="{x:.1f}" y1="{y - 6}" x2="{x:.1f}" y2="{y + plot_h}" stroke="{t["ink"]}" stroke-width="1.5" stroke-dasharray="4 3"/>')
        out.append(f'<text x="{x + 4:.1f}" y="{y - 8}" font-size="11" fill="{t["ink"]}">gqlize = 1×</text>')
    for qi, name in enumerate(names):
        gy = y + qi * (group_h + ROW_GAP) + ROW_GAP / 2
        out.append(f'<text x="{LABEL_W - 10}" y="{gy + group_h / 2 + 4:.1f}" font-size="12" fill="{t["ink"]}" text-anchor="end">{escape(name)}</text>')
        if all(s[2][qi] is None for s in series):
            out.append(f'<text x="{LABEL_W + 8}" y="{gy + group_h / 2 + 4:.1f}" font-size="11" fill="{t["ink2"]}" paint-order="stroke" stroke="{t["surface"]}" stroke-width="4">gqlize failed every request: no ratio</text>')
            continue
        for si, (label, color, values) in enumerate(series):
            v = values[qi]
            by = gy + si * (BAR + GAP)
            if v is None:
                out.append(f'<text x="{LABEL_W + 4}" y="{by + BAR - 1}" font-size="10" fill="{t["ink2"]}">failed</text>')
                continue
            w = max(sx(v) - LABEL_W, 1)
            tip = f"{label}, {name}: {fmt(v)}{unit}"
            out.append(f'<path d="{bar_path(LABEL_W, by, w, BAR)}" fill="{color}"><title>{escape(tip)}</title></path>')
            out.append(f'<text x="{LABEL_W + w + 4:.1f}" y="{by + BAR - 1}" font-size="10" fill="{t["ink2"]}" paint-order="stroke" stroke="{t["surface"]}" stroke-width="3" style="font-variant-numeric: tabular-nums">{fmt(v)}{escape(unit)}</text>')
    return y + plot_h + 34


def legend(out, y, entries, t):
    x = 0
    for label, color in entries:
        out.append(f'<rect x="{x}" y="{y}" width="12" height="12" rx="3" fill="{color}"/>')
        out.append(f'<text x="{x + 18}" y="{y + 10.5}" font-size="12" fill="{t["ink"]}">{escape(label)}</text>')
        x += 18 + len(label) * 6.6 + 22
    return y + 26


def chart(setup, title, js, runs, theme):
    t = THEMES[theme]
    names = list(js)
    rs = [(label, t["series"][i], runs[key]) for i, (key, label) in enumerate(ADAPTERS) if key in runs]
    out = []
    y = legend(out, 0, [("gqlize (JS)", t["js"])] + [(l, c) for l, c, _ in rs], t)
    y += 6
    speed = lambda mode: [
        (label, color, [run[n][mode]["ops"] / js[n][mode]["ops"] if js[n][mode]["ops"] else None for n in names])
        for label, color, run in rs
    ]
    y = panel(out, y, "One request at a time", "speed-up over gqlize (ops/s ratio)", names, speed("seq"), "×", t, baseline=1)
    y = panel(out, y, "16 requests in flight", "speed-up over gqlize (ops/s ratio)", names, speed("conc"), "×", t, baseline=1)
    mem = [("gqlize (JS)", t["js"], [js[n]["mem"]["peak_mb"] for n in names])] + [
        (label, color, [run[n]["mem"]["peak_mb"] for n in names]) for label, color, run in rs
    ]
    y = panel(out, y, "Peak memory", "resident set high-water mark of one process running that query (MiB)", names, mem, " MiB", t)
    h = y + 4
    head = (f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH + 24}" height="{h + 52}" viewBox="-12 -40 {WIDTH + 24} {h + 52}" '
            f'font-family=\'{FONT}\' role="img" aria-labelledby="t d">'
            f'<title id="t">gqlize vs gqlize-rs: {escape(title)}</title>'
            f'<desc id="d">Speed-up over gqlize per query, one at a time and with 16 in flight, and peak memory, for gqlize and gqlize-rs on SeaORM entities, SeaORM and Diesel. The README has the same numbers as tables.</desc>'
            f'<rect x="-12" y="-40" width="{WIDTH + 24}" height="{h + 52}" rx="8" fill="{t["surface"]}"/>'
            f'<text x="0" y="-16" font-size="17" font-weight="700" fill="{t["ink"]}">{escape(title)}</text>')
    return head + "".join(out) + "</svg>\n"


def table(js, runs):
    names = list(js)
    keys = [k for k, _ in ADAPTERS if k in runs]
    cols = ["gqlize"] + [dict(ADAPTERS)[k].replace("gqlize-rs · ", "") for k in keys]
    lines = []
    for title, get, f in (
        ("ops/s, one at a time", lambda r, n: r[n]["seq"]["ops"], "{:.0f}"),
        ("ops/s, 16 in flight", lambda r, n: r[n]["conc"]["ops"], "{:.0f}"),
        ("peak memory (MiB)", lambda r, n: r[n]["mem"]["peak_mb"], "{:.0f}"),
    ):
        lines.append(f"| {title} | " + " | ".join(cols) + " |")
        lines.append("| --- | " + " | ".join("---:" for _ in cols) + " |")
        for n in names:
            vals = [js] + [runs[k] for k in keys]
            cells = []
            for r in vals:
                v = get(r, n)
                if "16 in flight" in title and r[n]["conc"].get("errors") and not v:
                    cells.append("fails")
                else:
                    cells.append(f.format(v))
            lines.append(f"| {n} | " + " | ".join(cells) + " |")
        lines.append("")
    return "\n".join(lines)


def main():
    src, dst = sys.argv[1], sys.argv[2]
    os.makedirs(dst, exist_ok=True)
    for setup, title in SETUPS:
        js_path = os.path.join(src, f"{setup}-js.jsonl")
        if not os.path.exists(js_path):
            continue
        js = load(js_path)
        runs = {}
        for key, _ in ADAPTERS:
            p = os.path.join(src, f"{setup}-rs-{key}.jsonl")
            if os.path.exists(p):
                runs[key] = load(p)
        for theme in THEMES:
            with open(os.path.join(dst, f"{setup}-{theme}.svg"), "w") as f:
                f.write(chart(setup, title, js, runs, theme))
        print(f"### {title}\n")
        print(table(js, runs))


main()
