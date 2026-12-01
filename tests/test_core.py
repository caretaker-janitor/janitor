#!/usr/bin/python
# Copyright (C) 2022 Jelmer Vernooij <jelmer@jelmer.uk>
#
# This program is free software; you can redistribute it and/or modify
# it under the terms of the GNU General Public License as published by
# the Free Software Foundation; either version 3 of the License, or
# (at your option) any later version.
#
# This program is distributed in the hope that it will be useful,
# but WITHOUT ANY WARRANTY; without even the implied warranty of
# MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
# GNU General Public License for more details.
#
# You should have received a copy of the GNU General Public License
# along with this program.  If not, see <https://www.gnu.org/licenses/>.


import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import urlopen

from breezy.transport import get_transport_from_url

from janitor import set_user_agent, splitout_env, version_string


def test_splitout_env():
    assert splitout_env("ls") == ({}, "ls")
    assert splitout_env("PATH=/bin ls") == ({"PATH": "/bin"}, "ls")
    assert splitout_env("PATH=/bin FOO=bar ls") == (
        {"PATH": "/bin", "FOO": "bar"},
        "ls",
    )
    assert splitout_env("PATH=/bin FOO=bar ls -l") == (
        {"PATH": "/bin", "FOO": "bar"},
        "ls -l",
    )


def test_set_user_agent():
    seen = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append(self.headers.get("User-Agent"))
            self.send_response(200)
            self.send_header("Content-Length", "2")
            self.end_headers()
            self.wfile.write(b"ok")

        def log_message(self, format, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever)
    thread.start()
    url = f"http://127.0.0.1:{server.server_address[1]}/"
    try:
        set_user_agent("janitor-test/1.2.3")
        assert get_transport_from_url(url).get_bytes("file") == b"ok"
        with urlopen(url + "file") as response:
            assert response.read() == b"ok"
        set_user_agent(None)
        assert get_transport_from_url(url).get_bytes("file") == b"ok"
        with urlopen(url + "file") as response:
            assert response.read() == b"ok"
    finally:
        server.shutdown()
        server.server_close()
        thread.join()
    default = f"janitor/{version_string}"
    assert seen == ["janitor-test/1.2.3", "janitor-test/1.2.3", default, default]
