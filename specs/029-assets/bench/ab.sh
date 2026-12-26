#!/bin/bash
# Interleaved A/B/C/D runs, so machine load hits every variant alike. Serve each build's dist/ first:
#   O = an older stock build (OLD, default port 4723), M = the current stock build (MAIN, 4721),
#   B/C = the current build with prototype.patch applied (PROTO, 4722) plus the CSS below.
# Usage: ab.sh <out.jsonl> <reps>. CHROME_PROFILE is a scratch Chromium profile folder.
OUT=$1
OLD=${OLD:-http://127.0.0.1:4723}; MAIN=${MAIN:-http://127.0.0.1:4721}; PROTO=${PROTO:-http://127.0.0.1:4722}
PROFILE_DIR=${CHROME_PROFILE:-$HOME/snap/chromium/common/fofoca-bench}
FB="body,button,input{font-family:'Noto Sans',sans-serif!important} .grid{grid-template-columns:minmax(0,1fr) 330px!important;grid-template-rows:minmax(0,1fr)!important} .grid.single{grid-template-columns:minmax(0,1fr)!important}"
B=$(python3 -I -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1]))" "$FB")
C=$(python3 -I -c "import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1]))" "$FB .tx .line{content-visibility:auto;contain-intrinsic-size:auto 38px}")
run() {
  local r
  if [ $2 = wk ]; then r=$(timeout 300 python3 -I wk.py "$3/?$4" harness.js t=280 2>/dev/null | grep '^{' | tail -1)
  else r=$(timeout 300 node cdp.mjs "$3/?$4" harness.js "$PROFILE_DIR" 2>/dev/null | tail -1); fi
  echo "{\"tag\":\"$1\",\"engine\":\"$2\",\"q\":\"$4\",\"load\":\"$(cut -d' ' -f1 /proc/loadavg)\",\"r\":${r:-null}}" >> $OUT
}
for rep in $(seq 1 $2); do
  for e in wk cr; do
    for q in "suite=open&lines=1700$([ $e = wk ] && echo '&noaudio=1')" "suite=live&lines=1700&marks=100,1700"; do
      run O $e $OLD "$q"
      run M $e $MAIN "$q"
      run B $e $PROTO "$q&gcss=$B"
      run C $e $PROTO "$q&gcss=$C"
    done
  done
done
echo DONE > $OUT.done
