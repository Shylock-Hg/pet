#!/usr/bin/env python3
"""Run after cargo build --release -p pet-desktop with the 12 fps animation packs."""

from contextlib import contextmanager
import os
import select
import socket
import struct
import subprocess
from time import monotonic
import urllib.request


def words(*values):
    return struct.pack(f"={len(values)}I", *values)


def string(value):
    data = value.encode() + b"\0"
    return words(len(data)) + data.ljust((len(data) + 3) & ~3, b"\0")


class Compositor:
    """Model just the Wayland requests needed for a passive layer surface.

    Use a private WAYLAND_SOCKET so buffer releases and frame callbacks can be
    controlled independently. We never read pixels, so recv drops the shm fd.
    """

    def __init__(self, sock):
        self.sock = sock
        self.data = b""
        self.globals = {
            1: ("wl_compositor", 5),
            2: ("wl_shm", 1),
            3: ("zwlr_layer_shell_v1", 4),
            4: ("wl_output", 4),
        }
        self.objects = {1: "wl_display"}
        self.max_id = 1
        self.layers = {}
        self.buffers = {}
        self.pending = {}
        self.commits = 0

    def event(self, obj, opcode, payload=b""):
        self.sock.sendall(words(obj, ((8 + len(payload)) << 16) | opcode) + payload)

    def advertise(self, name):
        interface, version = self.globals[name]
        self.event(self.registry, 0, words(name) + string(interface) + words(version))

    def create(self, obj, interface):
        assert obj not in self.objects, f"reused live object {obj}"
        self.objects[obj] = interface
        self.max_id = max(self.max_id, obj)

    def delete(self, obj):
        self.event(1, 1, words(obj))  # wl_display.delete_id
        del self.objects[obj]

    def done(self, callback):
        self.event(callback, 0, words(0))
        self.delete(callback)

    def request(self, obj, opcode, args):
        first = args[0] if args else None
        match self.objects[obj], opcode:
            case "wl_display", 1:  # get_registry
                self.create(first, "wl_registry")
                self.registry = first
                for name in self.globals:
                    self.advertise(name)
            case "wl_display", 0:  # sync
                self.create(first, "wl_callback")
                self.done(first)
            case "wl_registry", 0:  # bind
                interface, _ = self.globals[first]
                self.create(args[-1], interface)
                if interface == "wl_output":
                    self.event(args[-1], 2)  # done
                elif interface == "wl_shm":
                    self.event(args[-1], 0, words(0))  # ARGB8888
            case "wl_compositor", 0:
                self.create(first, "wl_surface")
            case "wl_compositor", 1:
                self.create(first, "wl_region")
            case "wl_shm", 0:
                self.create(first, "wl_shm_pool")
            case "wl_shm_pool", 0:
                self.create(first, "wl_buffer")
            case "zwlr_layer_shell_v1", 0:
                self.create(first, "zwlr_layer_surface_v1")
                self.layer = first
                self.layers[args[1]] = first
            case "wl_surface", 1:  # attach
                self.buffers[obj] = first
            case "wl_surface", 3:  # frame
                assert obj not in self.pending, "multiple animation callbacks on one surface"
                self.create(first, "wl_callback")
                self.pending[obj] = first
            case "wl_surface", 6:  # commit
                if obj in self.layers:
                    self.event(self.layers.pop(obj), 0, words(1, 280, 252))  # configure
                if obj in self.buffers:
                    self.event(self.buffers.pop(obj), 0)  # release even when hidden
                    self.commits += 1
            case "wl_surface", 0:
                if obj in self.pending:
                    # A destroyed surface may never receive callback.done.
                    self.delete(self.pending.pop(obj))
                self.delete(obj)
            case ("wl_buffer" | "wl_region" | "wl_output"), 0:
                self.delete(obj)
            case "zwlr_layer_surface_v1", 7:
                self.delete(obj)

    def receive(self):
        return self.sock.recv(65536)

    def dispatch(self, timeout):
        if not select.select([self.sock], [], [], max(timeout, 0))[0]:
            return
        data = self.receive()
        assert data, "pet-desktop disconnected"
        self.data += data
        while len(self.data) >= 8:
            obj, header = struct.unpack_from("=II", self.data)
            size = header >> 16
            if len(self.data) < size:
                break
            args = struct.unpack(f"={size // 4 - 2}I", self.data[8:size])
            self.request(obj, header & 0xffff, args)
            self.data = self.data[size:]

    def refresh(self):
        for callback in self.pending.values():
            self.done(callback)
        self.pending.clear()

    def run(self, seconds, visible, hz=120):
        commits = self.commits
        end = monotonic() + seconds
        refresh = monotonic()
        while monotonic() < end:
            if visible and monotonic() >= refresh:
                self.refresh()
                refresh += 1 / hz
            self.dispatch((min(refresh, end) if visible else end) - monotonic())
        return self.commits - commits

    def replace(self, hotplug):
        if hotplug:
            old = max(self.globals)
            self.event(self.registry, 1, words(old))  # global_remove
            self.globals[old + 1] = self.globals.pop(old)
            self.advertise(old + 1)
        else:
            self.event(self.layer, 1)  # closed
        commits = self.commits
        deadline = monotonic() + 2
        while self.commits == commits:
            assert monotonic() < deadline, "replacement never drew"
            self.dispatch(0.05)
        assert len(self.pending) == 1


def check(display):
    # Start hidden and continue releasing every attached buffer.
    assert display.run(1, visible=False) == 1
    assert len(display.pending) == 1
    for _ in range(3):
        frames = display.run(1, visible=True)
        assert 11 <= frames <= 13, f"expected 12 fps, saw {frames} commits"
        assert display.run(0.25, visible=False) <= 1
        assert len(display.pending) == 1

    # A leaked callback per replacement drives the high-water mark up
    # linearly even though the server returns every ID.
    initial = display.max_id
    for cycle in range(100):
        display.replace(hotplug=cycle % 2 == 0)
    assert display.max_id <= initial + 8, (initial, display.max_id)
    assert display.run(0.25, visible=False) == 0
    assert 11 <= display.run(1, visible=True) <= 13
    print(f"12 fps resumed after 100 replacements, highest object ID {display.max_id}")


class PopupCompositor(Compositor):
    """Independently cover the toplevel or its xdg popup."""

    def __init__(self, sock, presentation):
        super().__init__(sock)
        self.globals[3] = ("xdg_wm_base", 3)
        if presentation:
            self.globals[5] = ("wp_presentation", 1)
        self.callback_limit = 1 if presentation else 2
        self.cover_popup = False
        self.shm = None
        self.regions = {}
        self.surfaces = {}
        self.roles = {}
        self.popup = None
        self.callbacks = []
        self.feedback = []
        self.alpha = []

    def receive(self):
        data, fds, _, _ = socket.recv_fds(self.sock, 65536, 1)
        if fds:
            assert self.shm is None
            self.shm = fds[0]
        return data

    def request(self, obj, opcode, args):
        match self.objects[obj], opcode:
            case "xdg_wm_base", 1:
                self.create(args[0], "xdg_positioner")
            case "xdg_wm_base", 2:
                self.create(args[0], "xdg_surface")
                self.surfaces[args[0]] = args[1]
            case "xdg_surface", 1 | 2:
                surface = self.surfaces[obj]
                self.roles[surface] = (obj, args[0])
                if opcode == 1:
                    self.create(args[0], "xdg_toplevel")
                    self.parent = surface
                else:
                    self.create(args[0], "xdg_popup")
                    self.popup = surface
            case "xdg_positioner", 0:
                self.delete(obj)
            case "wp_presentation", 1:
                assert args[0] == self.popup
                self.create(args[1], "wp_presentation_feedback")
                self.feedback.append(args[1])
            case "wl_surface", 3 if obj == self.popup:
                # One animation callback plus the separate input guard
                # when wp_presentation is unavailable.
                assert len(self.callbacks) < self.callback_limit, "popup callback backlog"
                self.create(args[0], "wl_callback")
                self.callbacks.append(args[0])
            case _:
                if self.objects[obj] == "wl_shm_pool" and opcode == 0:
                    buf, offset, _, height, stride, _ = args
                    self.regions[buf] = (height * stride, offset)
                if self.objects[obj] == "wl_surface" and opcode == 6:
                    if obj in self.roles:
                        xdg, role = self.roles.pop(obj)
                        if obj == self.popup:
                            self.event(role, 0, words(0, 0, 340, 360))
                        else:
                            self.event(role, 0, words(280, 252, 0))
                        self.event(xdg, 0, words(1))
                    elif obj == self.popup and obj in self.buffers:
                        # Read the actual ARGB pixels before releasing the buffer.
                        pixels = os.pread(self.shm, *self.regions[self.buffers[obj]])
                        self.alpha.append(max(pixels[3::4]))
                super().request(obj, opcode, args)

    def refresh(self):
        if self.cover_popup:
            return super().refresh()
        for feedback in self.feedback:
            self.event(feedback, 1, words(0, 1, 0, 16666667, 0, 1, 0))  # presented
            self.delete(feedback)
        self.feedback.clear()
        for callback in self.callbacks:
            self.done(callback)
        self.callbacks.clear()


@contextmanager
def desktop(*args):
    server, client = socket.socketpair()
    with server, client:
        env = dict(os.environ, WAYLAND_SOCKET=str(client.fileno()), PET_SCALE="1")
        env.pop("PET_API_TOKEN", None)
        pet = subprocess.Popen(
            ["target/release/pet-desktop", "--no-state", "--no-sound", *args],
            env=env,
            pass_fds=[client.fileno()],
            stdout=subprocess.PIPE,
            text=True,
        )
        client.close()
        try:
            yield server, pet
        finally:
            pet.terminate()
            pet.wait(timeout=3)


def check_popup(presentation):
    with desktop("--no-layer-shell", "--listen", "127.0.0.1:0") as (server, pet):
        display = PopupCompositor(server, presentation)
        try:
            api = pet.stdout.readline().split()[-1]
            assert display.run(0.25, visible=False) == 1
            parent_callback = display.pending[display.parent]
            req = urllib.request.Request(
                api + "/v1/alerts",
                data=b'{"title":"Visible popup"}',
                headers={"Content-Type": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=2):
                pass
            display.run(0.8, visible=True, hz=60)
            assert display.pending == {display.parent: parent_callback}
            print(f"wp_presentation={presentation}, popup alpha {display.alpha}")
            assert display.alpha[-1] == 255, "popup fade stalled behind covered parent"
            assert display.commits == 1 + len(display.alpha), "covered parent redrew"

            # Let the pet animate while the popup misses two age updates.
            # Only the first update should commit before its callback arrives.
            display.cover_popup = True
            before = len(display.alpha)
            assert display.run(1.5, visible=True, hz=60) >= 15
            assert len(display.alpha) == before + 1
            assert len(display.callbacks) == 1
            display.cover_popup = False
            display.run(0.2, visible=True, hz=60)
            assert len(display.alpha) == before + 2
        finally:
            if display.shm is not None:
                os.close(display.shm)


if __name__ == "__main__":
    with desktop("--no-http") as (server, _):
        check(Compositor(server))
    for presentation in (True, False):
        check_popup(presentation)
