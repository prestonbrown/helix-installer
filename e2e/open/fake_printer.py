#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""A Moonraker on 127.0.0.1:7125 that takes one G-code command and then never shows HelixScreen,
so an install stays under way with the printer changed. Commands go to stdout."""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ANSWERS = {
    "/printer/info": {"state": "ready", "hostname": "fakeprinter", "state_message": ""},
    "/server/info": {"klippy_connected": True, "klippy_state": "ready"},
    "/machine/system_info": {"system_info": {
        "cpu_info": {"model": "Raspberry Pi 4 Model B", "processor": "aarch64", "cpu_count": 4},
        "available_services": ["klipper", "moonraker"], "service_state": {}}},
    "/printer/objects/list": {"objects": ["print_stats", "toolhead", "configfile"]},
    "/printer/objects/query": {"eventtime": 1.0, "status": {"print_stats": {"state": "standby"}}},
}


class Moonraker(BaseHTTPRequestHandler):
    def answer(self):
        path = self.path.split("?")[0]
        self.rfile.read(int(self.headers.get("content-length") or 0))
        if path == "/printer/gcode/script":
            print("gcode", self.path, flush=True)
            result = "ok"
        elif path in ANSWERS:
            result = ANSWERS[path]
        else:
            self.send_error(404)
            return
        body = json.dumps({"result": result}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = answer

    def log_message(self, *_):
        pass


ThreadingHTTPServer(("127.0.0.1", 7125), Moonraker).serve_forever()
