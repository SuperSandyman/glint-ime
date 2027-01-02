"""Minimal Wayland peer. No desktop, real keyboard or installed IME required."""
import os
import socket
import struct
import subprocess
import tempfile


def words(*args):
    return struct.pack(f"={len(args)}I", *args)


def string(value):
    data = value.encode() + b"\0"
    return words(len(data)) + data + bytes(-len(data) % 4)


def check(peer, v2):
    peer.settimeout(4)

    def send(obj, opcode, data=b"", fd=None):
        packet = words(obj, opcode | ((len(data) + 8) << 16)) + data
        if fd is None:
            peer.sendall(packet)
        else:
            socket.send_fds(peer, [packet], [fd])

    def expect(obj, opcode):
        header = peer.recv(8, socket.MSG_WAITALL)
        target, code, size = struct.unpack("=IHH", header)
        data = peer.recv(size - 8, socket.MSG_WAITALL) if size > 8 else b""
        assert (target, code) == (obj, opcode), (target, code, obj, opcode, data)
        return data

    def last(data):
        return int.from_bytes(data[-4:], "little")

    registry = last(expect(1, 1))
    sync = last(expect(1, 0))
    names = (["wl_seat", "zwp_input_method_manager_v2", "zwp_virtual_keyboard_manager_v1"]
             if v2 else ["zwp_input_method_v1"])
    if not v2:
        names.append("zwp_input_panel_v1")
    names.extend(["wl_compositor", "wl_shm"])
    for i, name in enumerate(names, 1):
        send(registry, 0, words(i) + string(name) + words(1))
    send(sync, 0, words(0))
    ids = [None] * len(names)
    for _ in names:
        bind = expect(registry, 0)
        ids[last(bind[:4]) - 1] = last(bind)
    if v2:
        method = last(expect(ids[1], 0))
        send(method, 0)  # activate
        send(method, 5)  # done
        forward = last(expect(ids[2], 0))
        grab = last(expect(method, 5))
    else:
        method = forward = 0xff000000
        send(ids[0], 0, words(method))
        send(method, 4, words(17))  # commit_state
        grab = last(expect(method, 9))

    keymap = subprocess.check_output(["xkbcli", "compile-keymap", "--layout", "us"]) + b"\0"
    with tempfile.TemporaryFile() as file:
        file.write(keymap)
        file.seek(0)
        send(grab, 0, words(1, len(keymap)), file.fileno())
    if v2:
        assert expect(forward, 0) == words(1, len(keymap))

    def press(code):
        for down in (1, 0):
            send(grab, 1 if v2 else 3, words(42, 100, code, down))

    def preedit(text):
        if v2:
            assert expect(method, 1).startswith(string(text))
            assert expect(method, 3) == words(1)
        else:
            expect(method, 4)
            assert expect(method, 2).startswith(words(17) + string(text))

    press(30)  # A
    preedit("あ")
    press(57)  # Space triggers conversion and an anchored candidate surface
    compositor, shm = ids[-2:]
    surface = last(expect(compositor, 0))
    region = last(expect(compositor, 1))
    assert expect(surface, 5) == words(region)
    expect(region, 0)
    role = expect(method, 4) if v2 else expect(ids[1], 0)
    assert last(role) == surface
    popup = last(role[:4])
    if not v2:
        expect(popup, 1)  # set_overlay_panel
    pool = last(expect(shm, 0)[:4])
    buffer = last(expect(pool, 0)[:4])
    expect(pool, 1)
    assert expect(surface, 1) == words(buffer, 0, 0)
    expect(surface, 2)  # damage
    expect(surface, 6)  # commit
    expect(buffer, 0)
    press(28)  # Enter
    if v2:
        expect(popup, 0)
    expect(surface, 0)
    assert expect(method, 0 if v2 else 1) == (b"" if v2 else words(17)) + string("あ")
    preedit("")
    send(method, 4 if v2 else 2, words(0, 8))  # password
    if v2:
        send(method, 5)
    press(30)
    for down in (1, 0):
        assert expect(forward, 1 if v2 else 10) == (b"" if v2 else words(42)) + words(100, 30, down)
    print(f"input-method-v{2 if v2 else 1} passed")


for version in (False, True):
    with tempfile.TemporaryDirectory() as home:
        server, client = socket.socketpair()
        with server, client:
            env = dict(os.environ, HOME=home, XDG_CONFIG_HOME=home, XDG_DATA_HOME=home,
                       WAYLAND_SOCKET=str(client.fileno()))
            env["GLINT_IME_CONFIG"] = os.path.join(home, "config.toml")
            with open(env["GLINT_IME_CONFIG"], "w") as config:
                config.write("[conversion]\npreview_count = 0\n")
            with subprocess.Popen(["target/wl/glint-wayland"], env=env,
                                  pass_fds=(client.fileno(),)) as proc:
                client.close()
                try:
                    check(server, version)
                finally:
                    proc.terminate()
