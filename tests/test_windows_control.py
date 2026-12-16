"""Windows control channel: loopback TCP port + per-run token.

The token server and the endpoint reader are plain asyncio TCP, so they are
tested on every platform; the end-to-end serve test runs only on Windows.
"""

from __future__ import annotations

import asyncio
import json
import os
import socket
import subprocess
import sys
import time
from contextlib import asynccontextmanager

import pytest

from freefall import server
from freefall.config import Config
from freefall.mcp import Bridge


async def ask(port, payload):
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    try:
        writer.write((json.dumps(payload) + "\n").encode())
        await writer.drain()
        return json.loads(await reader.readline())
    finally:
        writer.close()


def test_control_port_needs_the_run_token_and_removes_its_endpoint(tmp_path):
    async def run():
        path = tmp_path / "control-1.json"
        control = await server._start_windows_control(server.Hub(Config()), path)
        async with control:
            endpoint = json.loads(path.read_text(encoding="utf-8"))
            assert set(endpoint) == {"port", "token"} and len(endpoint["token"]) == 64
            port = endpoint["port"]
            assert await ask(port, {"op": "tasks"}) == {"error": "unauthorized"}
            assert await ask(port, {"op": "tasks", "token": "wrong"}) == {"error": "unauthorized"}
            assert await ask(port, {"op": "tasks", "token": endpoint["token"]}) == {"offline": True}
        assert not path.exists()

    asyncio.run(run())


def test_bridge_reads_the_endpoint_or_falls_back(tmp_path):
    async def run():
        async def handler(reader, writer):
            writer.close()

        listener = await asyncio.start_server(handler, "127.0.0.1", 0)
        port = listener.sockets[0].getsockname()[1]
        good = tmp_path / "good.json"
        good.write_text(json.dumps({"port": port, "token": "tok-123"}), encoding="utf-8")
        reader, writer, token = await Bridge._open_windows(good)
        assert token == "tok-123"
        writer.close()
        for bad in ({"port": port}, {"port": "x", "token": "t"}, {"port": port, "token": 5}, []):
            (tmp_path / "bad.json").write_text(json.dumps(bad), encoding="utf-8")
            assert await Bridge._open_windows(tmp_path / "bad.json") is None, bad
        assert await Bridge._open_windows(tmp_path / "missing.json") is None
        listener.close()
        await asyncio.wait_for(listener.wait_closed(), 5)

    asyncio.run(run())


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only end to end")
def test_windows_serve_and_bridge_end_to_end(monkeypatch, tmp_path):
    import freefall.mcp as mcp

    async def run():
        ready = asyncio.get_running_loop().create_future()
        real_listen = server.listen

        @asynccontextmanager
        async def capture_port(*args, **kwargs):
            # The original listener: after the patch below, `server.listen` is
            # this function, which called itself and never reached `ready`.
            async with real_listen(*args, **kwargs) as listener:
                ready.set_result(listener.sockets[0].getsockname()[1])
                yield listener

        control = tmp_path / "control.json"
        monkeypatch.setattr(server, "listen", capture_port)
        monkeypatch.setattr(server, "socket_path", lambda port: control)
        monkeypatch.setattr(mcp, "socket_path", lambda port: control)
        task = asyncio.create_task(server.serve("127.0.0.1", 0, Config()))
        try:
            await asyncio.wait_for(ready, 5)
            for _ in range(100):
                if control.exists():
                    break
                await asyncio.sleep(0.01)
            bridge = Bridge()
            # No app connected: the brain answers offline and the bridge uses
            # its local dry-run session.
            assert isinstance(await bridge.call("tasks"), list)
            await bridge.close()
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        assert not control.exists()

    asyncio.run(run())


WINDOWS_ONLY = pytest.mark.skipif(sys.platform != "win32", reason="Windows console control events")


@WINDOWS_ONLY
def test_console_handler_removes_the_endpoint_and_leaves_ctrl_c_to_python(tmp_path):
    endpoint = tmp_path / "control-1234.json"
    endpoint.write_text("{}", encoding="utf-8")

    async def run():
        with server._ConsoleStop(endpoint) as stop:
            assert stop.installed, "no console: the handler could not be installed"
            assert stop._control(server._CTRL_C_EVENT) is False
            assert endpoint.exists(), "Ctrl+C: serve() unwinds and removes it"
            endpoint.write_text("{}", encoding="utf-8")
            assert stop._control(server._CTRL_CLOSE_EVENT) is True
            assert not endpoint.exists(), "a closing console never comes back to serve()"
            endpoint.write_text("{}", encoding="utf-8")
            assert stop._control(server._CTRL_BREAK_EVENT) is True
            assert not endpoint.exists()
            # Then it ends serve() the way Ctrl+C does.
            await asyncio.sleep(3600)

    with pytest.raises(KeyboardInterrupt):
        asyncio.run(run())


# Join the brain's console and send its process group Ctrl+Break, from a
# helper process: the test's own console is left alone.
_CTRL_BREAK = """
import ctypes, sys, time
k = ctypes.windll.kernel32
pid = int(sys.argv[1])
k.FreeConsole()
ok = k.AttachConsole(pid) and k.GenerateConsoleCtrlEvent(1, pid)
time.sleep(1)
k.FreeConsole()
sys.exit(0 if ok else 1)
"""


@WINDOWS_ONLY
def test_ctrl_break_ends_the_brain_and_removes_its_endpoint(tmp_path):
    """A real brain process, stopped the way a supervisor stops a hidden one."""
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    # Path.home() is USERPROFILE on Windows: the endpoint lands here, not in the real one.
    env = {**os.environ, "USERPROFILE": str(tmp_path)}
    command = [sys.executable, "-m", "freefall.cli", "serve", "--host", "127.0.0.1", "--port", str(port)]
    command += ["--provider", "fake:demo", "--decider", "local"]
    brain = subprocess.Popen(
        command,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW,
    )
    endpoint = tmp_path / ".freefall" / f"control-{port}.json"
    try:
        deadline = time.monotonic() + 60
        while not endpoint.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        assert endpoint.exists(), "the brain wrote no endpoint"
        helper = subprocess.run(
            [sys.executable, "-c", _CTRL_BREAK, str(brain.pid)], capture_output=True, text=True, timeout=30
        )
        assert helper.returncode == 0, helper.stderr
        out, _ = brain.communicate(timeout=30)
    finally:
        if brain.poll() is None:
            brain.kill()
            brain.communicate()
    assert brain.returncode == 0, out
    assert not endpoint.exists(), "the endpoint stayed behind"
