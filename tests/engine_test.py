"""Tests the pure request handling of irodori_engine.py. Run: python3 -m unittest tests/engine_test.py"""
import base64
import gc
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys
import threading
import time
import unittest
from urllib import request
import weakref

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import irodori_engine  # noqa: E402
from irodori_engine import decode_references, run_captured  # noqa: E402


def item(fmt, data=b"AUDIO"):
    return {"format": fmt, "data": base64.b64encode(data).decode()}


class DecodeReferences(unittest.TestCase):
    def test_keeps_order_and_lowercases_the_format(self):
        self.assertEqual(decode_references([item("M4A", b"a"), item("wav", b"b")]), [("m4a", b"a"), ("wav", b"b")])

    def test_missing_references_mean_none(self):
        self.assertEqual(decode_references(None), [])

    def test_formats_that_could_form_a_path_are_rejected(self):
        for fmt in ["", "../x", "wav/x", "a.b", "toolongext"]:
            with self.assertRaises(ValueError, msg=fmt):
                decode_references([item(fmt)])

    def test_invalid_base64_is_rejected(self):
        with self.assertRaises(ValueError):
            decode_references([{"format": "wav", "data": "not base64!"}])


class OutOfMemoryError(RuntimeError):
    """Stands in for torch.OutOfMemoryError, whose message need not say "out of memory"."""


class ReleaseAfterFailure(unittest.TestCase):
    def run_failing(self, exc):
        released = []

        def call():
            raise exc

        reply = run_captured(call, lambda: released.append(True))
        return reply, released

    def test_out_of_memory_releases_and_keeps_the_error(self):
        for exc in [RuntimeError("CUDA out of memory. Tried to allocate 20.00 MiB"), OutOfMemoryError("CUDA error")]:
            reply, released = self.run_failing(exc)
            self.assertEqual(released, [True], msg=exc)
            self.assertEqual((reply["ok"], reply["error_type"], reply["error"]), (False, type(exc).__name__, str(exc)))

    def test_release_runs_after_the_failed_call_frees_its_locals(self):
        class Model:
            pass

        refs, alive = [], []

        def call():
            model = Model()  # a half-loaded model, referenced only by the failing frame
            refs.append(weakref.ref(model))
            raise RuntimeError("CUDA out of memory")

        def release():
            gc.collect()
            alive.append(refs[0]() is not None)

        run_captured(call, release)
        self.assertEqual(alive, [False])

    def test_other_errors_do_not_release(self):
        for exc in [ValueError("bad input"), RuntimeError("connection reset")]:
            self.assertEqual(self.run_failing(exc)[1], [], msg=exc)

    def test_success_does_not_release(self):
        released = []
        self.assertTrue(run_captured(lambda: {}, lambda: released.append(True))["ok"])
        self.assertEqual(released, [])

    def test_a_failing_release_keeps_the_error_reply(self):
        def release():
            raise RuntimeError("release failed")

        reply = run_captured(lambda: (_ for _ in ()).throw(RuntimeError("out of memory")), release)
        self.assertEqual((reply["ok"], reply["error"]), (False, "out of memory"))
        self.assertIn("release failed", reply["engine_log"])


class ConfigParsing(unittest.TestCase):
    def test_idle_unload_seconds_defaults_and_special_values(self):
        self.assertEqual(irodori_engine.parse_idle_unload_seconds(None), 60.0)
        self.assertEqual(irodori_engine.parse_idle_unload_seconds(""), 60.0)
        self.assertEqual(irodori_engine.parse_idle_unload_seconds("0"), 0.0)
        self.assertEqual(irodori_engine.parse_idle_unload_seconds("15.5"), 15.5)
        self.assertIsNone(irodori_engine.parse_idle_unload_seconds("-1"))
        self.assertIsNone(irodori_engine.parse_idle_unload_seconds("off"))
        self.assertIsNone(irodori_engine.parse_idle_unload_seconds("none"))
        with self.assertRaises(ValueError):
            irodori_engine.parse_idle_unload_seconds("bogus")

    def test_lease_client_from_env(self):
        self.assertIsNone(irodori_engine.RouterLeaseClient.from_env({}, port=7861))
        client = irodori_engine.RouterLeaseClient.from_env(
            {"COMFY_ROUTER_URL": "http://127.0.0.1:8187/"},
            port=7861,
        )
        self.assertIsNotNone(client)
        self.assertEqual(client.router_url, "http://127.0.0.1:8187")
        self.assertEqual(client.gpu_group, "rtx3060")
        self.assertEqual(client.free_url, "http://127.0.0.1:7861/unload")

        custom = irodori_engine.RouterLeaseClient.from_env(
            {
                "COMFY_ROUTER_URL": "http://127.0.0.1:8187",
                "COMFY_ROUTER_GPU_GROUP": "all",
                "COMFY_ROUTER_LEASE_HOLDER": "tts-worker",
                "COMFY_ROUTER_LEASE_TTL_SECS": "120",
                "COMFY_ROUTER_LEASE_WAIT_SECS": "30",
                "IRODORI_ENGINE_SELF_URL": "off",
            },
            port=7861,
        )
        self.assertEqual(custom.gpu_group, "all")
        self.assertEqual(custom.holder, "tts-worker")
        self.assertEqual(custom.ttl_secs, 120)
        self.assertEqual(custom.wait_secs, 30)
        self.assertIsNone(custom.free_url)


class IdleUnloaderTests(unittest.TestCase):
    def test_fires_after_delay_unless_cancelled(self):
        lock = threading.Lock()
        fired = threading.Event()
        calls = []
        unloader = irodori_engine.IdleUnloader(
            lock=lock,
            delay_seconds=0.05,
            release_fn=lambda: (calls.append(True), fired.set()),
        )
        unloader.schedule()
        unloader.cancel()
        time.sleep(0.08)
        self.assertEqual(calls, [])

        unloader.schedule()
        self.assertTrue(fired.wait(timeout=1.0))
        self.assertEqual(len(calls), 1)
        unloader.cancel()


class FakeUpstream:
    MAX_GRADIO_CANDIDATES = 1

    def __init__(self):
        self.cleared = 0
        self.generated = 0

    def _run_generation(self, **_params):
        self.generated += 1
        out = Path("out.wav")
        out.write_bytes(b"RIFFWAVE")
        return [{"value": str(out)}, "seed_used: 42", "done"]

    def _clear_runtime_cache(self):
        self.cleared += 1


class MockRouter:
    def __init__(self):
        self.acquired = []
        self.released = []
        self.allow_acquire = threading.Event()
        self.allow_acquire.set()
        self.in_acquire = threading.Event()
        self._seq = 0
        outer = self

        class RouterHandler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                return

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                body = json.loads(raw or b"{}")
                if self.path == "/api/lease":
                    outer.in_acquire.set()
                    outer.allow_acquire.wait(timeout=5.0)
                    outer._seq += 1
                    lid = f"lease-{outer._seq}"
                    outer.acquired.append(body)
                    reply = json.dumps({"id": lid, "gpu_group": body["gpu_group"], "holder": body["holder"], "ttl_secs": body["ttl_secs"], "expires_in_secs": body["ttl_secs"]}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(reply)))
                    self.end_headers()
                    self.wfile.write(reply)
                    return
                if self.path.endswith("/renew"):
                    reply = json.dumps({"ok": True}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(reply)))
                    self.end_headers()
                    self.wfile.write(reply)
                    return
                self.send_response(404)
                self.end_headers()

            def do_DELETE(self):
                outer.released.append(self.path)
                reply = json.dumps({"released": True}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(reply)))
                self.end_headers()
                self.wfile.write(reply)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), RouterHandler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self):
        return f"http://127.0.0.1:{self.port}"

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def post_json(url, payload):
    req = request.Request(
        url,
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with request.urlopen(req, timeout=5.0) as resp:
        return resp.status, json.loads(resp.read().decode())


class EngineLeaseAndUnloadIntegration(unittest.TestCase):
    def start_engine(self, router_url, idle_unload_seconds):
        upstream = FakeUpstream()
        released = []
        released_event = threading.Event()

        def release_fn(u):
            u._clear_runtime_cache()
            released.append(True)
            released_event.set()

        lease_client = irodori_engine.RouterLeaseClient(
            router_url=router_url,
            gpu_group="rtx3060",
            holder="irodori-engine",
            ttl_secs=60,
            wait_secs=10,
            free_url=None,
        )
        server = irodori_engine.create_server(
            host="127.0.0.1",
            port=0,
            upstream=upstream,
            lease_client=lease_client,
            idle_unload_seconds=idle_unload_seconds,
            release_fn=release_fn,
        )
        port = server.server_address[1]
        lease_client.free_url = f"http://127.0.0.1:{port}/unload"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server, port, upstream, released, released_event

    def test_generate_acquires_lease_releases_and_auto_unloads_after_idle(self):
        router = MockRouter()
        server, port, upstream, released, released_event = self.start_engine(router.url, idle_unload_seconds=0.06)
        try:
            st, body = post_json(f"http://127.0.0.1:{port}/generate", {"params": {"text": "テスト"}})
            self.assertEqual(st, 200)
            self.assertTrue(body["ok"])
            self.assertEqual(len(router.acquired), 1)
            self.assertEqual(router.acquired[0]["free_url"], f"http://127.0.0.1:{port}/unload")
            self.assertEqual(router.released, ["/api/lease/lease-1?freed=false"])
            self.assertTrue(released_event.wait(timeout=1.0), "idle unload should trigger")
            self.assertEqual(len(released), 1)
            self.assertEqual(upstream.cleared, 1)

            # Manual /free alias also calls release_fn cleanly.
            st, body = post_json(f"http://127.0.0.1:{port}/free", {})
            self.assertEqual(st, 200)
            self.assertTrue(body["ok"])
            self.assertEqual(len(released), 2)
        finally:
            server.shutdown()
            server.server_close()
            router.close()

    def test_zero_idle_unload_frees_immediately_and_marks_lease_freed(self):
        router = MockRouter()
        server, port, _upstream, released, _event = self.start_engine(router.url, idle_unload_seconds=0.0)
        try:
            st, body = post_json(f"http://127.0.0.1:{port}/generate", {"params": {"text": "即解放"}})
            self.assertEqual(st, 200)
            self.assertTrue(body["ok"])
            self.assertEqual(len(released), 1)
            self.assertEqual(router.released, ["/api/lease/lease-1?freed=true"])
        finally:
            server.shutdown()
            server.server_close()
            router.close()

    def test_unload_does_not_deadlock_while_generate_waits_for_lease(self):
        router = MockRouter()
        router.allow_acquire.clear()
        server, port, _upstream, released, _event = self.start_engine(router.url, idle_unload_seconds=60.0)
        try:
            gen_result = {}

            def run_gen():
                gen_result["res"] = post_json(f"http://127.0.0.1:{port}/generate", {"params": {"text": "待機"}})

            t = threading.Thread(target=run_gen, daemon=True)
            t.start()
            self.assertTrue(router.in_acquire.wait(timeout=2.0), "generate should be waiting on lease")

            # While /generate is blocked waiting for router lease, /unload must still reply immediately.
            st, body = post_json(f"http://127.0.0.1:{port}/unload", {})
            self.assertEqual(st, 200)
            self.assertTrue(body["ok"])
            self.assertEqual(len(released), 1)

            router.allow_acquire.set()
            t.join(timeout=3.0)
            self.assertFalse(t.is_alive(), "generate should complete once lease is granted")
            self.assertEqual(gen_result["res"][0], 200)
        finally:
            router.allow_acquire.set()
            server.shutdown()
            server.server_close()
            router.close()


if __name__ == "__main__":
    unittest.main()
