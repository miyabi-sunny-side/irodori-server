#!/usr/bin/env python3
"""Minimal local HTTP stub of MioTTS (`mio_tts_app.py`) for GPU-free Rust integration tests."""
from __future__ import annotations

import base64
import io
import json
import struct
import sys
import threading
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def make_wav_bytes(seconds: float = 1.2, sample_rate: int = 16000) -> bytes:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(sample_rate)
        n = int(seconds * sample_rate)
        w.writeframes(struct.pack("<h", 0) * n)
    return buf.getvalue()


WAV_BYTES = make_wav_bytes()
WAV_B64 = base64.b64encode(WAV_BYTES).decode("ascii")

STATE = {
    "builtin": ["jp_female", "jp_male"],
    "custom": [],
    "unloaded": 0,
    "last_tts": None,
}
LOCK = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:
        return

    def _send_json(self, status: int, payload: dict) -> None:
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self) -> None:
        if self.path == "/health":
            self._send_json(200, {
                "status": "ok",
                "codec_loaded": False,
                "default_model": "MioTTS-1.2B-Q8_0.gguf",
                "models_count": 2,
            })
            return
        if self.path == "/v1/models":
            self._send_json(200, {
                "default_model": "MioTTS-1.2B-Q8_0.gguf",
                "models": [
                    {"id": "MioTTS-0.4B-Q8_0.gguf", "label": "0.4B (Fast)", "default": False},
                    {"id": "MioTTS-1.2B-Q8_0.gguf", "label": "1.2B (Balanced)", "default": True},
                    {"id": "MioTTS-2.6B-Q8_0.gguf", "label": "2.6B (Quality)", "default": False},
                ],
            })
            return
        if self.path == "/v1/presets":
            with LOCK:
                presets = STATE["builtin"] + STATE["custom"]
                self._send_json(200, {
                    "presets": presets,
                    "builtin": list(STATE["builtin"]),
                    "custom": list(STATE["custom"]),
                })
            return
        self._send_json(404, {"detail": "not found"})

    def do_POST(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length > 0 else b""
        if self.path == "/unload":
            with LOCK:
                STATE["unloaded"] += 1
            self._send_json(200, {"ok": True, "unloaded_models": ["MioTTS-1.2B-Q8_0.gguf"]})
            return
        if self.path == "/v1/tts":
            req = json.loads(raw.decode("utf-8"))
            llm = req.get("llm") or {}
            model = llm.get("model") or "MioTTS-1.2B-Q8_0.gguf"
            ref = req.get("reference") or {}
            if ref.get("type") == "base64":
                decoded = base64.b64decode(ref.get("data", ""))
                if not decoded:
                    self._send_json(400, {"detail": "empty reference"})
                    return
            with LOCK:
                STATE["last_tts"] = req
            self._send_json(200, {
                "audio": WAV_B64,
                "format": "base64",
                "model": model,
                "sample_rate": 16000,
                "audio_sec": 1.2,
                "rtf": 0.25,
                "token_count": 42,
                "normalized_text": req.get("text", ""),
                "timings": {"llm_sec": 0.2, "parse_sec": 0.01, "codec_sec": 0.09, "total_sec": 0.3},
            })
            return
        if self.path == "/v1/presets":
            # Minimal multipart parse for preset_id.
            text = raw.decode("latin1")
            marker = 'name="preset_id"\r\n\r\n'
            idx = text.find(marker)
            if idx < 0:
                self._send_json(400, {"detail": "missing preset_id"})
                return
            rest = text[idx + len(marker):]
            preset_id = rest.split("\r\n", 1)[0].strip()
            with LOCK:
                if preset_id not in STATE["custom"] and preset_id not in STATE["builtin"]:
                    STATE["custom"].append(preset_id)
                presets = STATE["builtin"] + STATE["custom"]
                self._send_json(200, {
                    "preset_id": preset_id,
                    "presets": presets,
                    "builtin": list(STATE["builtin"]),
                    "custom": list(STATE["custom"]),
                })
            return
        self._send_json(404, {"detail": "not found"})

    def do_DELETE(self) -> None:
        if self.path.startswith("/v1/presets/"):
            preset_id = self.path.removeprefix("/v1/presets/").strip()
            with LOCK:
                if preset_id in STATE["builtin"]:
                    self._send_json(403, {"detail": "cannot delete builtin"})
                    return
                if preset_id not in STATE["custom"]:
                    self._send_json(404, {"detail": "preset not found"})
                    return
                STATE["custom"].remove(preset_id)
                presets = STATE["builtin"] + STATE["custom"]
                self._send_json(200, {
                    "deleted": preset_id,
                    "presets": presets,
                    "builtin": list(STATE["builtin"]),
                    "custom": list(STATE["custom"]),
                })
            return
        self._send_json(404, {"detail": "not found"})


def main() -> None:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    print(port, flush=True)

    def watch_stdin() -> None:
        sys.stdin.read()
        server.shutdown()

    threading.Thread(target=watch_stdin, daemon=True).start()
    server.serve_forever()


if __name__ == "__main__":
    main()
