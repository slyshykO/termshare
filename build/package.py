"""Build, audit and smoke-test one native Termshare archive. Python 3, stdlib only."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
EXE = "termshare.exe" if os.name == "nt" else "termshare"


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8").strip()


def build(host):
    messages = output("cargo", "build", "--locked", "--release", "--target", host,
                      "-p", "termshare", "--bin", "termshare",
                      "--message-format", "json-render-diagnostics")
    packages = set()
    binary = None
    for line in messages.splitlines():
        item = json.loads(line)
        if item["reason"] == "compiler-artifact":
            packages.add(item["package_id"])
            if item["target"]["name"] == "termshare" and item["executable"]:
                binary = Path(item["executable"])
    if binary is None:
        raise RuntimeError("Cargo did not produce the native binary")
    return binary, packages


def notices(host, ids):
    # Include build dependencies and proc macros from the actual build, but
    # exclude unused targets and dev dependencies pulled in by cargo metadata.
    metadata = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                                 "--filter-platform", host))
    packages = {p["id"]: p for p in metadata["packages"]}
    yield "Termshare third-party notices\n"
    yield "The following notices apply to their respective dependencies.\n"
    for package_id in sorted(ids - set(metadata["workspace_members"])):
        pkg = packages[package_id]
        crate = Path(pkg["manifest_path"]).parent
        files = {f for f in crate.iterdir() if f.is_file() and
                 f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"))}
        if pkg["license_file"]:
            files.add(crate / pkg["license_file"])
        if not files:
            raise RuntimeError(f"Missing license text for {package_id}")
        yield f"\n{'=' * 72}\n{pkg['name']} {pkg['version']}  {pkg['license'] or 'see below'}\n"
        for path in sorted(files):
            yield f"\n{path.name}\n{path.read_text(encoding='utf-8')}\n"


def smoke(archive, version):
    # Extract the archive we just created outside the checkout. The installed
    # program and its children get no Cargo, Rust or external program on PATH.
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        shutil.unpack_archive(archive, root)
        binary = root / EXE
        env = dict(os.environ, PATH=str(root), TERMSHARE_RUNTIME_DIR=str(root / "ipc"))
        for key in ("CARGO_HOME", "RUSTUP_HOME", "RUSTC"):
            env.pop(key, None)

        def run(*args):
            return subprocess.check_output([binary, *args], cwd=root, env=env,
                                           encoding="utf-8", timeout=15).strip()

        if run("--version") != version:
            raise RuntimeError("Packaged version mismatch")
        start = time.monotonic()
        run("daemon", "start")
        try:
            print(f"Daemon startup {(time.monotonic() - start) * 1000:.0f} ms")
            if "ipc=v1" not in run("daemon", "status"):
                raise RuntimeError("Unexpected daemon protocol")
            sid = run("run", "--name", "smoke", "--detached", "--", str(binary), "--version")
            deadline = time.monotonic() + 15
            while True:
                info = json.loads(run("info", sid, "--json"))
                if info["state"] == "exited":
                    break
                if time.monotonic() > deadline or info["state"] == "failed":
                    raise RuntimeError(f"Packaged child failed: {info}")
                time.sleep(0.05)
            if info["exit_code"] != 0 or info["incomplete"] or version not in run("log", sid):
                raise RuntimeError("Packaged PTY did not capture the version")
        finally:
            run("daemon", "stop", "--force")


def main():
    host = output("rustc", "-vV").split("host: ")[1].splitlines()[0]
    binary, packages = build(host)
    version = output(binary, "--version")
    name = re.sub(r"[^a-zA-Z0-9._+-]", "-", version)
    print(f"{version} on {host}, {binary.stat().st_size} bytes, {len(packages)} crates")
    dest = ROOT / "target" / "dist"
    dest.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / "package"
        stage.mkdir()
        shutil.copy2(binary, stage / EXE)
        for doc in ("codex.toml", "troubleshooting.md", "release-checks.md"):
            shutil.copyfile(ROOT / "docs" / doc, stage / doc)
        (stage / "THIRD-PARTY-NOTICES.txt").write_text("".join(notices(host, packages)), encoding="utf-8")
        fmt = "zip" if os.name == "nt" else "gztar"
        archive = Path(shutil.make_archive(str(Path(tmp) / f"{name}-{host}"), fmt, stage))
        smoke(archive, version)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        shutil.copyfile(archive, dest / archive.name)
        checksum = dest / (archive.name + ".sha256")
        checksum.write_bytes(f"{digest}  {archive.name}\n".encode("ascii"))
        print(checksum.read_text().strip())


if __name__ == "__main__":
    main()
