"""Minimal read-only Hyprland socket fixture; no compositor or windows touched."""
import os
import socket
from pathlib import Path

root = Path(os.environ['XDG_RUNTIME_DIR']) / 'hypr' / os.environ['HYPRLAND_INSTANCE_SIGNATURE']
root.mkdir(parents=True)
with socket.socket(socket.AF_UNIX) as server:
    server.bind(str(root / '.socket.sock'))
    server.listen()
    while True:
        conn, _ = server.accept()
        with conn:
            request = conn.recv(8192)
            if request == b'j/version':
                conn.sendall(b'{"tag": "fixture"}')
                continue
            if request not in {b'j/clients', b'j/monitors', b'j/workspaces'}:
                raise SystemExit(f'unexpected Hyprland request: {request!r}')
            conn.sendall(b'[]')
