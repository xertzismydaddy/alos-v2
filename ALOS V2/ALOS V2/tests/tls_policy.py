"""Exercise the release binary using disposable certificates on Linux."""
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory

def openssl(*args):
    subprocess.run(["openssl", *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

def cert(name, role):
    openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-days", "1", "-subj", "/CN=localhost",
            "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-addext", "basicConstraints=critical,CA:FALSE",
            "-addext", "extendedKeyUsage=" + role,
            "-out", name + ".pem", "-keyout", name + ".key")

def connect(root, identity=None, version=ssl.TLSVersion.TLSv1_3):
    ctx=ssl.create_default_context(cafile=root+".pem")
    ctx.minimum_version=ctx.maximum_version=version
    ctx.set_alpn_protocols(["http/1.1"])
    if identity:
        ctx.load_cert_chain(identity+".pem",identity+".key")
    with socket.create_connection(("127.0.0.1",port),timeout=3) as tcp:
        with ctx.wrap_socket(tcp,server_hostname="localhost") as tls:
            tls.sendall(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            return tls.recv(4096).startswith(b"HTTP/1.1 200")

def rejected(*args):
    try:
        return not connect(*args)
    except (ssl.SSLError,ConnectionResetError):
        return True

exe=Path(sys.argv[1]).resolve()
with TemporaryDirectory() as tmp:
    os.chdir(tmp)
    for name in ("server","next"):
        cert(name,"serverAuth")
    for name in ("client","other"):
        cert(name,"clientAuth")
    env=dict(os.environ,AK_CERT="server.pem",AK_KEY="server.key",AK_TLS13_ONLY="1",AK_CLIENT_CA="client.pem")
    proc=subprocess.Popen([exe,"127.0.0.1:0"],env=env,stderr=subprocess.PIPE,text=True)
    try:
        port=int(proc.stderr.readline().split("https://127.0.0.1:")[1].split()[0])
        assert connect("server","client")
        assert rejected("server")
        assert rejected("server","other")
        assert rejected("server","client",ssl.TLSVersion.TLSv1_2)
        Path("server.key").write_bytes(Path("next.key").read_bytes())
        proc.send_signal(signal.SIGHUP)
        assert "reload failed" in proc.stderr.readline()
        assert connect("server","client")
        Path("server.pem").write_bytes(Path("next.pem").read_bytes())
        proc.send_signal(signal.SIGHUP)
        assert "Reloaded" in proc.stderr.readline()
        assert connect("next","client")
        assert rejected("next")
        print("TLS 1.3 only, client identity checks and live reload passed")
    finally:
        proc.terminate()
        proc.wait(timeout=5)
