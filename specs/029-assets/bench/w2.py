# Two whisper-servers on the one GPU, one 30 s window each, concurrently vs one after the other.
import os, subprocess, sys, threading, time, urllib.request
sys.argv = ["wbench", "x", "1"]; exec(open("wbench.py").read().split("port = free_port()")[0])  # helpers only
def start():
    port = free_port(); url = f"http://127.0.0.1:{port}"
    p = subprocess.Popen([BIN, "-m", MODEL, "-dev", "0", "-t", "2", "--host", "127.0.0.1", "--port", str(port)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=dict(os.environ, LD_LIBRARY_PATH=os.path.dirname(BIN)))
    while True:
        try:
            if urllib.request.urlopen(url + "/", timeout=2).status == 200: return p, url
        except Exception: pass
        if p.poll() is not None: sys.exit("died")
        time.sleep(0.1)
(a, ua), (b, ub) = start(), start()
vram = subprocess.run(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader"], capture_output=True, text=True).stdout.strip()
W = [wav(0, 30), wav(30, 60)]
post(ua, W[0]); post(ub, W[1])  # warm
for rep in range(2):
    t = time.time(); post(ua, W[0]); post(ua, W[1]); seq = time.time() - t
    t = time.time(); th = [threading.Thread(target=post, args=(u, w)) for u, w in ((ua, W[0]), (ub, W[1]))]; [x.start() for x in th]; [x.join() for x in th]; par = time.time() - t
    print(f"two 30 s windows: one server sequential {seq:.1f} s, two servers concurrent {par:.1f} s → {seq/par:.2f}x; VRAM with both loaded {vram}; load {open('/proc/loadavg').read().split()[0]}")
a.terminate(); b.terminate(); a.wait(); b.wait()
