"""Inference engine for irodori-server: an HTTP server on 0.0.0.0:IRODORI_ENGINE_PORT (7861).

POST /info, /generate, /unload and /free take and return JSON. Generations run one at a time,
optionally coordinated through comfy-router's GPU group lease API so ComfyUI and Irodori-TTS can
share one GPU safely without OOM. Idle models are unloaded automatically after
IRODORI_IDLE_UNLOAD_SECONDS (default 60s; 0 unloads right after each generation; off/-1 disables).
"""
from __future__ import annotations

import base64
import contextlib
import gc
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import re
import sys
import tempfile
import threading
import traceback
from urllib import error as urlerror, request as urlrequest

os.environ.setdefault("GRADIO_ANALYTICS_ENABLED", "False")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")
os.environ.setdefault("DO_NOT_TRACK", "1")
os.environ.setdefault("WANDB_MODE", "disabled")

ROOT = Path(__file__).resolve().parent
REPO = ROOT / "Irodori-TTS"
FORMAT = re.compile(r"[a-z0-9]{1,8}")
DEFAULT_IDLE_UNLOAD_SECONDS = 60.0
DEFAULT_GPU_GROUP = "rtx3060"
DEFAULT_LEASE_HOLDER = "irodori-engine"
DEFAULT_LEASE_TTL_SECS = 300
DEFAULT_LEASE_WAIT_SECS = 120


def load_upstream():
    import importlib.util
    sys.path.insert(0, str(REPO))
    spec = importlib.util.spec_from_file_location("irodori_upstream", REPO / "gradio_app_voicedesign.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def decode_references(items):
    """[{format, data(base64)}] -> [(extension, bytes)]; the extension becomes part of a file name."""
    references = []
    for item in items or []:
        fmt = str(item.get("format", "")).lower()
        if not FORMAT.fullmatch(fmt):
            raise ValueError(f"unsupported reference format: {fmt!r}")
        references.append((fmt, base64.b64decode(item.get("data", ""), validate=True)))
    return references


def parse_idle_unload_seconds(raw):
    """Parses IRODORI_IDLE_UNLOAD_SECONDS: None/blank -> 60s, off/none/<0 -> disabled, >=0 -> seconds."""
    if raw is None:
        return DEFAULT_IDLE_UNLOAD_SECONDS
    text = str(raw).strip().lower()
    if not text:
        return DEFAULT_IDLE_UNLOAD_SECONDS
    if text in ("off", "none", "false"):
        return None
    value = float(text)
    if not math.isfinite(value):
        raise ValueError(f"invalid idle unload seconds: {raw!r}")
    if value < 0.0:
        return None
    return value


def info(upstream, _body):
    from irodori_tts.gradio_emoji_palette import EMOJI_PALETTE_ITEMS
    import torch
    devices = upstream.list_available_runtime_devices()
    capability = list(torch.cuda.get_device_capability()) if "cuda" in devices else None
    return {
        "devices": devices,
        "cuda_capability": capability,
        "precisions": {device: upstream._precision_choices_for_device(device) for device in devices},
        "max_candidates": upstream.MAX_GRADIO_CANDIDATES,
        "emojis": [{"emoji": i.emoji, "label": i.label, "description": i.description} for i in EMOJI_PALETTE_ITEMS],
    }


def generate(upstream, body):
    references = decode_references(body.get("references"))
    params = dict(body["params"])
    count = upstream.MAX_GRADIO_CANDIDATES
    with tempfile.TemporaryDirectory(prefix="irodori-engine-") as work:
        paths = []
        for index, (fmt, data) in enumerate(references):
            path = Path(work, f"ref_{index:02d}.{fmt}")
            path.write_bytes(data)
            paths.append(str(path))
        params["ref_wavs"] = paths or None
        # Upstream saves into "gradio_outputs_voicedesign" under the working directory.
        os.chdir(work)
        try:
            result = upstream._run_generation(**params)
        finally:
            os.chdir(ROOT)
        wavs = [base64.b64encode(Path(work, item["value"]).read_bytes()).decode()
                for item in result[:count] if item.get("value")]
    detail, timing = result[count:]
    seed = next((line.split(":", 1)[1].strip() for line in detail.splitlines() if line.startswith("seed_used:")), None)
    return {"wavs": wavs, "log": f"{detail}\n\n{timing}", "seed": seed}


def is_out_of_memory(exc):
    """torch raises OutOfMemoryError, or a RuntimeError saying so; the server matches the same words."""
    return type(exc).__name__ == "OutOfMemoryError" or "out of memory" in str(exc).lower()


def release_memory(upstream):
    """Drops the cached model and whatever a failed load left behind, returning VRAM to CUDA."""
    upstream._clear_runtime_cache()
    gc.collect()
    import torch
    if torch.cuda.is_available():
        torch.cuda.empty_cache()


def unload(upstream, _body):
    release_memory(upstream)
    return {}


OPS = {"info": info, "generate": generate, "unload": unload, "free": unload}


def run_captured(call, release):
    """Runs call() with fds 1 and 2 captured; returns its reply with ok and engine_log.

    After an out-of-memory failure it calls release() before replying."""
    sys.stdout.flush()
    sys.stderr.flush()
    saved = os.dup(1), os.dup(2)
    with tempfile.TemporaryFile() as capture:
        os.dup2(capture.fileno(), 1)
        os.dup2(capture.fileno(), 2)
        try:
            out_of_memory = False
            try:
                reply = call()
                reply["ok"] = True
            except Exception as exc:  # reported to the server, which maps it to a user message
                traceback.print_exc()
                reply = {"ok": False, "error_type": type(exc).__name__, "error": str(exc),
                         "trace": traceback.format_exc()}
                out_of_memory = is_out_of_memory(exc)
            # Outside the except block, so the failed call's frames and tensors are already unreferenced.
            if out_of_memory:
                try:
                    release()
                except Exception:
                    traceback.print_exc()
        finally:
            sys.stdout.flush()
            sys.stderr.flush()
            for fd, original in zip((1, 2), saved):
                os.dup2(original, fd)
                os.close(original)
        capture.seek(0)
        log = capture.read().decode("utf-8", "replace")
    sys.stderr.write(log)
    sys.stderr.flush()
    reply["engine_log"] = log
    return reply


class IdleUnloader:
    """Runs release_fn under lock once no new work arrives for delay_seconds."""

    def __init__(self, lock, delay_seconds, release_fn):
        self._model_lock = lock
        self._delay_seconds = delay_seconds
        self._release_fn = release_fn
        self._state_lock = threading.Lock()
        self._seq = 0
        self._timer = None

    def cancel(self):
        with self._state_lock:
            self._seq += 1
            if self._timer is not None:
                self._timer.cancel()
                self._timer = None

    def schedule(self):
        if self._delay_seconds is None or self._delay_seconds <= 0.0:
            return
        with self._state_lock:
            self._seq += 1
            target_seq = self._seq
            if self._timer is not None:
                self._timer.cancel()
            timer = threading.Timer(self._delay_seconds, self._fire, args=(target_seq,))
            timer.daemon = True
            self._timer = timer
            timer.start()

    def _fire(self, target_seq):
        with self._model_lock:
            with self._state_lock:
                if self._seq != target_seq:
                    return
                self._timer = None
            try:
                self._release_fn()
            except Exception:
                traceback.print_exc()


class LeaseGuard:
    """Active GPU group lease with background renewal until exit."""

    def __init__(self, client):
        self._client = client
        self.lease_id = None
        self.freed = False
        self._stop = threading.Event()
        self._renewer = None

    def mark_freed(self):
        self.freed = True

    def __enter__(self):
        self.lease_id = self._client.acquire()
        interval = max(5.0, self._client.ttl_secs / 3.0)
        self._renewer = threading.Thread(target=self._renew_loop, args=(interval,), daemon=True)
        self._renewer.start()
        return self

    def _renew_loop(self, interval):
        while not self._stop.wait(interval):
            if self.lease_id is not None:
                self._client.renew(self.lease_id)

    def __exit__(self, exc_type, exc, tb):
        self._stop.set()
        if self._renewer is not None:
            self._renewer.join(timeout=2.0)
        if self.lease_id is not None:
            self._client.release(self.lease_id, freed=self.freed)
        return False


class RouterLeaseClient:
    """HTTP client for comfy-router's /api/lease endpoints (standard library only)."""

    def __init__(self, router_url, gpu_group=DEFAULT_GPU_GROUP, holder=DEFAULT_LEASE_HOLDER,
                 ttl_secs=DEFAULT_LEASE_TTL_SECS, wait_secs=DEFAULT_LEASE_WAIT_SECS, free_url=None):
        self.router_url = router_url.rstrip("/")
        self.gpu_group = gpu_group
        self.holder = holder
        self.ttl_secs = int(ttl_secs)
        self.wait_secs = int(wait_secs)
        self.free_url = free_url

    @classmethod
    def from_env(cls, env, port):
        router_url = (env.get("COMFY_ROUTER_URL") or "").strip()
        if not router_url:
            return None
        gpu_group = (env.get("COMFY_ROUTER_GPU_GROUP") or DEFAULT_GPU_GROUP).strip()
        holder = (env.get("COMFY_ROUTER_LEASE_HOLDER") or DEFAULT_LEASE_HOLDER).strip()
        ttl_secs = int(env.get("COMFY_ROUTER_LEASE_TTL_SECS") or DEFAULT_LEASE_TTL_SECS)
        wait_secs = int(env.get("COMFY_ROUTER_LEASE_WAIT_SECS") or DEFAULT_LEASE_WAIT_SECS)
        raw_self = env.get("IRODORI_ENGINE_SELF_URL")
        if raw_self is None or not raw_self.strip():
            free_url = f"http://127.0.0.1:{port}/unload"
        elif raw_self.strip().lower() in ("off", "none", "false"):
            free_url = None
        else:
            base = raw_self.strip().rstrip("/")
            free_url = base if base.endswith(("/unload", "/free")) else f"{base}/unload"
        return cls(
            router_url=router_url,
            gpu_group=gpu_group,
            holder=holder,
            ttl_secs=ttl_secs,
            wait_secs=wait_secs,
            free_url=free_url,
        )

    def hold(self):
        return LeaseGuard(self)

    def acquire(self):
        payload = {
            "gpu_group": self.gpu_group,
            "holder": self.holder,
            "ttl_secs": self.ttl_secs,
            "wait_secs": self.wait_secs,
        }
        if self.free_url:
            payload["free_url"] = self.free_url
        req = urlrequest.Request(
            f"{self.router_url}/api/lease",
            data=json.dumps(payload).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urlrequest.urlopen(req, timeout=self.wait_secs + 15) as resp:
                data = json.loads(resp.read().decode())
        except urlerror.HTTPError as exc:
            detail = exc.read().decode("utf-8", "replace")
            raise RuntimeError(f"GPU lease denied ({exc.code}): {detail}") from exc
        except urlerror.URLError as exc:
            raise RuntimeError(f"comfy-router unreachable for GPU lease: {exc}") from exc
        lease_id = data.get("id")
        if not lease_id:
            raise RuntimeError(f"comfy-router lease reply missing id: {data!r}")
        return str(lease_id)

    def renew(self, lease_id):
        req = urlrequest.Request(
            f"{self.router_url}/api/lease/{lease_id}/renew",
            data=json.dumps({"ttl_secs": self.ttl_secs}).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urlrequest.urlopen(req, timeout=10) as resp:
                return 200 <= resp.status < 300
        except Exception as exc:
            print(f"irodori-engine: lease renew failed: {exc}", file=sys.stderr, flush=True)
            return False

    def release(self, lease_id, freed=False):
        flag = "true" if freed else "false"
        req = urlrequest.Request(
            f"{self.router_url}/api/lease/{lease_id}?freed={flag}",
            method="DELETE",
        )
        try:
            with urlrequest.urlopen(req, timeout=10) as resp:
                return 200 <= resp.status < 300
        except urlerror.HTTPError as exc:
            if exc.code == 404:
                return True
            print(f"irodori-engine: lease release failed ({exc.code})", file=sys.stderr, flush=True)
            return False
        except Exception as exc:
            print(f"irodori-engine: lease release failed: {exc}", file=sys.stderr, flush=True)
            return False


class EngineServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, server_address, handler_class, upstream, lease_client=None,
                 idle_unload_seconds=DEFAULT_IDLE_UNLOAD_SECONDS, release_fn=release_memory):
        self.upstream = upstream
        self.lease_client = lease_client
        self.idle_unload_seconds = idle_unload_seconds
        self.release_fn = release_fn
        self.generate_lock = threading.Lock()
        self.model_lock = threading.Lock()
        self.idle_unloader = IdleUnloader(
            lock=self.model_lock,
            delay_seconds=idle_unload_seconds,
            release_fn=lambda: self.release_fn(self.upstream),
        )
        super().__init__(server_address, handler_class)

    def server_close(self):
        self.idle_unloader.cancel()
        super().server_close()


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        srv: EngineServer = self.server  # type: ignore[assignment]
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        op_name = self.path.strip("/")

        if op_name == "generate":
            reply = self._handle_generate(srv, raw)
        elif op_name in ("unload", "free"):
            reply = self._handle_unload(srv)
        else:
            reply = self._handle_other(srv, op_name, raw)

        data = json.dumps(reply, ensure_ascii=False).encode()
        self.send_response(200 if reply["ok"] else 500)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _handle_generate(self, srv: EngineServer, raw: bytes):
        with srv.generate_lock:
            lease_ctx = srv.lease_client.hold() if srv.lease_client is not None else contextlib.nullcontext()
            try:
                with lease_ctx as lease:
                    with srv.model_lock:
                        srv.idle_unloader.cancel()

                        def on_oom():
                            srv.release_fn(srv.upstream)
                            if lease is not None:
                                lease.mark_freed()

                        reply = run_captured(
                            lambda: generate(srv.upstream, json.loads(raw or b"{}")),
                            on_oom,
                        )
                        if srv.idle_unload_seconds == 0.0:
                            try:
                                srv.release_fn(srv.upstream)
                                if lease is not None:
                                    lease.mark_freed()
                            except Exception:
                                traceback.print_exc()
                        elif srv.idle_unload_seconds is not None and srv.idle_unload_seconds > 0.0:
                            srv.idle_unloader.schedule()
                        return reply
            except Exception as exc:
                traceback.print_exc()
                return {
                    "ok": False,
                    "error_type": type(exc).__name__,
                    "error": str(exc),
                    "trace": traceback.format_exc(),
                    "engine_log": "",
                }

    def _handle_unload(self, srv: EngineServer):
        with srv.model_lock:
            srv.idle_unloader.cancel()
            return run_captured(
                lambda: (srv.release_fn(srv.upstream), {})[1],
                lambda: srv.release_fn(srv.upstream),
            )

    def _handle_other(self, srv: EngineServer, op_name: str, raw: bytes):
        with srv.model_lock:
            def call():
                op = OPS.get(op_name)
                if op is None:
                    raise ValueError(f"unknown op: {self.path}")
                return op(srv.upstream, json.loads(raw or b"{}"))

            return run_captured(call, lambda: srv.release_fn(srv.upstream))


def create_server(host, port, upstream, lease_client=None,
                  idle_unload_seconds=DEFAULT_IDLE_UNLOAD_SECONDS, release_fn=release_memory):
    return EngineServer(
        (host, port),
        Handler,
        upstream=upstream,
        lease_client=lease_client,
        idle_unload_seconds=idle_unload_seconds,
        release_fn=release_fn,
    )


def check(backend):
    """Dependency and device check run by irodori.sh before the engine uses this environment."""
    import soundfile  # noqa: F401
    import torch
    import torchaudio  # noqa: F401
    import torchcodec  # noqa: F401
    if backend == "cu128" and not torch.cuda.is_available():
        raise SystemExit("CUDA is unavailable. Check the NVIDIA driver or rerun with --backend cpu.")
    if backend == "xpu" and not torch.xpu.is_available():
        raise SystemExit("Intel XPU is unavailable. Check the driver or rerun with --backend cpu.")
    load_upstream()
    print(f"Dependency check passed. Python: {sys.executable}; PyTorch: {torch.__version__}")


def main():
    if sys.argv[1:2] == ["--check"]:
        check(sys.argv[2] if len(sys.argv) > 2 else "cpu")
        return
    port = int(os.environ.get("IRODORI_ENGINE_PORT", "7861"))
    idle_unload = parse_idle_unload_seconds(os.environ.get("IRODORI_IDLE_UNLOAD_SECONDS"))
    lease_client = RouterLeaseClient.from_env(os.environ, port=port)
    upstream = load_upstream()
    server = create_server(
        "0.0.0.0",
        port,
        upstream=upstream,
        lease_client=lease_client,
        idle_unload_seconds=idle_unload,
    )
    lease_note = f", lease={lease_client.router_url} ({lease_client.gpu_group})" if lease_client else ""
    idle_note = f", idle_unload={idle_unload}s" if idle_unload is not None else ", idle_unload=off"
    print(f"irodori engine listening on 0.0.0.0:{port}{lease_note}{idle_note}", file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
