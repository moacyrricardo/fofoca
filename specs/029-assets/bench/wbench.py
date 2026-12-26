# Whisper server benchmark (spec 029 baseline): load time, per-request time, server CPU time, WER.
# Starts whisper-server like fofoca-core/servers.rs does, posts WAV windows like whisper.rs does.
# usage: python3 -I wbench.py <label> <reps> [extra server flags...]
import io, json, os, re, socket, subprocess, sys, time, urllib.request, uuid, wave

BIN = os.path.expanduser("~/.local/share/fofoca/bin/whisper/whisper-server")
MODEL = os.environ.get("WMODEL", os.path.expanduser("~/.local/share/fofoca/models/ggml-large-v3-turbo-q5_0.bin"))
CLIP = os.environ["FOFOCA_BENCH_WAV"]  # 16 kHz mono speech, e.g. the 75 s pt-BR clip of spec 001
REF = os.environ["FOFOCA_BENCH_REF"]  # its reference text
label, reps, extra = sys.argv[1], int(sys.argv[2]), sys.argv[3:]

def free_port():
    s = socket.socket(); s.bind(("127.0.0.1", 0)); p = s.getsockname()[1]; s.close(); return p

def cpu_s(pid):
    f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
    return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")

w = wave.open(CLIP); SR = w.getframerate(); PCM = w.readframes(w.getnframes())
def wav(a_s, b_s):
    b = io.BytesIO(); o = wave.open(b, "wb"); o.setnchannels(1); o.setsampwidth(2); o.setframerate(SR)
    o.writeframes(PCM[int(a_s * SR) * 2:int(b_s * SR) * 2]); o.close(); return b.getvalue()

def post(url, data, prompt=""):
    bd = uuid.uuid4().hex; parts = []
    for k, v in (("language", "pt"), ("response_format", "vtt")) + ((("prompt", prompt),) if prompt else ()):
        parts.append(f'--{bd}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
    parts.append(f'--{bd}\r\nContent-Disposition: form-data; name="file"; filename="chunk.wav"\r\nContent-Type: audio/wav\r\n\r\n'.encode() + data + b"\r\n")
    body = b"".join(parts) + f"--{bd}--\r\n".encode()
    req = urllib.request.Request(url + "/inference", data=body, headers={"Content-Type": f"multipart/form-data; boundary={bd}"})
    return urllib.request.urlopen(req, timeout=600).read().decode()

def vtt_text(body):
    out = []
    for blk in body.split("\n\n"):
        lines = [l for l in blk.splitlines() if "-->" not in l and l.strip() and l.strip() != "WEBVTT"]
        t = " ".join(l.strip() for l in lines)
        if t and not (t.startswith("[") and t.endswith("]")) and not (t.startswith("(") and t.endswith(")")):
            out.append(t)
    return " ".join(out)

def wer(ref, hyp):
    n = lambda s: re.findall(r"\w+", s.lower())
    r, h = n(ref), n(hyp)
    d = list(range(len(h) + 1))
    for i in range(1, len(r) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(h) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (r[i - 1] != h[j - 1])); prev, d[j] = d[j], cur
    return d[len(h)] / max(1, len(r))

port = free_port(); url = f"http://127.0.0.1:{port}"
gpu = "-ng" not in extra
cmd = [BIN, "-m", MODEL] + ([] if not gpu else ["-dev", "0"]) + (["-t", "4"] if "-t" not in extra else []) + extra + ["--host", "127.0.0.1", "--port", str(port)]
env = dict(os.environ, LD_LIBRARY_PATH=os.path.dirname(BIN))
t0 = time.time()
p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
while True:
    try:
        if urllib.request.urlopen(url + "/", timeout=2).status == 200: break
    except Exception: pass
    if p.poll() is not None: sys.exit(f"server died: {p.returncode}")
    time.sleep(0.1)
load_s = time.time() - t0
res = {"label": label, "flags": " ".join(extra), "load_s": round(load_s, 2), "loadavg": open("/proc/loadavg").read().split()[0]}
# app's live/offline unit: one 30 s window; and a short 10 s window (adaptive live chunks)
for name, (a, b) in {"win30": (0, 30), "win10": (30, 40)}.items():
    walls, cpus = [], []
    for _ in range(reps):
        c0, w0 = cpu_s(p.pid), time.time()
        post(url, wav(a, b)); walls.append(time.time() - w0); cpus.append(cpu_s(p.pid) - c0)
    walls.sort(); cpus.sort()
    res[name] = {"wall_s": [round(x, 2) for x in walls], "median_wall_s": round(walls[len(walls) // 2], 2), "median_server_cpu_s": round(cpus[len(cpus) // 2], 2)}
# whole clip in ~30 s windows with the rolling prompt, as the offline path does → RTF and WER
w0, c0, hyp, prompt, a = time.time(), cpu_s(p.pid), [], "", 0.0
total = len(PCM) / 2 / SR
while a < total:
    b = min(total, a + 30.0)
    t = vtt_text(post(url, wav(a, b), prompt[-200:])); hyp.append(t); prompt += " " + t; a = b
res["clip"] = {"audio_s": round(total, 1), "wall_s": round(time.time() - w0, 2), "rtf": round((time.time() - w0) / total, 3), "server_cpu_s": round(cpu_s(p.pid) - c0, 2), "wer_pct": round(100 * wer(open(REF).read(), " ".join(hyp)), 1)}
p.terminate(); p.wait()
print(json.dumps(res))
