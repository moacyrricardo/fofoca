# Summarize harness runs: medians across repeats, per engine and size.
import json, sys, statistics as st
from collections import defaultdict
rows = [json.loads(l) for l in open(sys.argv[1])]
g = defaultdict(list)
for d in rows:
    r = d["r"]
    if not r or "error" in r: print("ERROR", d["engine"], d["q"], (r or {}).get("error", "")[:200]); continue
    key = (d["engine"], r["suite"], r.get("lines") if r["suite"] != "meetings" else r.get("meetings"))
    g[key].append(r)
med = lambda xs: round(st.median(xs), 1) if xs else None
for (eng, suite, n), rs in sorted(g.items(), key=lambda k: (k[0][1], k[0][0], k[0][2] or 0)):
    if suite == "open":
        f = lambda path: med([eval("r" + path) for r in rs if eval("r" + path) is not None])
        print(f"{eng} open lines={n} runs={len(rs)} nodes={rs[0]['dom_nodes_transcript']}"
              f" | open {f('[\"open_meeting\"][\"total_ms\"]')}"
              f" | sum→tx {f('[\"summary_to_transcript\"][\"total_ms\"]')} (script {f('[\"summary_to_transcript\"][\"script_ms\"]')} layout {f('[\"summary_to_transcript\"][\"layout_ms\"]')})"
              f" | again {f('[\"summary_to_transcript_again\"][\"total_ms\"]')} | tx→sum {f('[\"transcript_to_summary\"][\"total_ms\"]')}"
              f" | speakers {f('[\"to_speakers\"][\"total_ms\"]')} | back {f('[\"back_to_list\"][\"total_ms\"]')}"
              f" | heap {rs[0].get('js_heap_mb')}MB")
        if eng == "cr":
            for k in ("scroll_frames", "replay_frames"):
                v = [r[k] for r in rs if r.get(k) and "p95_ms" in r[k]]
                if v: print(f"     {k}: fps {med([x['fps'] for x in v])} p95 {med([x['p95_ms'] for x in v])} max {med([x['max_ms'] for x in v])} >33ms {med([x['over_33ms'] for x in v])}")
            v = [r["click_line_seek"]["total_ms"] for r in rs if r.get("click_line_seek")]
            if v: print(f"     click line → seek: {med(v)} ms")
    elif suite == "meetings":
        print(f"{eng} meetings n={n} runs={len(rs)} | back to list {med([r['back_median_ms'] for r in rs])} ms | filter {med([r['filter_click']['total_ms'] for r in rs])} ms | first list {med([r['first_list_since_nav_ms'] for r in rs])} ms since nav")
    elif suite == "live":
        print(f"{eng} live runs={len(rs)} heap {rs[0].get('js_heap_mb')}MB")
        for i, m in enumerate(rs[0]["growth"]):
            print(f"     lines {m['lines']:5}: new line {med([r['growth'][i]['new_line_ms'] for r in rs])} ms (max {max(r['growth'][i]['new_line_max_ms'] for r in rs)}) | status tick {med([r['growth'][i]['status_tick_ms'] for r in rs])} ms")
        if eng == "cr":
            v = [r["frames_with_ticks"] for r in rs]
            print(f"     frames at 3400 lines with ticks: fps {med([x['fps'] for x in v])} p95 {med([x['p95_ms'] for x in v])} >33ms {med([x['over_33ms'] for x in v])}")
