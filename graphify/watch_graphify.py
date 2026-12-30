"""Local Graphify watcher. Requires Python 3.12, watchfiles, pwsh and graphify."""
import argparse
import logging
from logging.handlers import RotatingFileHandler
from pathlib import Path
import os
import subprocess
import time

from watchfiles import watch

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "graphify" / "local"
SCRIPT = ROOT / "graphify" / "Update-Graphify.ps1"
STOP = OUT / "watch.stop"
LOCK = OUT / "watch.lock"
SKIP = {"target", "obj", ".venv", "__pycache__", "node_modules", "testresults"}
SCOPE = {"program", "program.tests", "tools", ".github"}


def relevant(relative):
    parts = relative.lower().replace("\\", "/").split("/")
    if parts[0] in {"artifacts", "minecraft", "localsources", "graphify", ".git"}:
        return False
    if any(part in SKIP for part in parts[:-1]):
        return False
    if parts[-1].endswith(".rs") or parts[-1] in {"cargo.toml", "cargo.lock"}:
        return True
    if parts[0] not in SCOPE:
        return parts == [".gitignore"]
    return ("bin" not in parts and parts[:2] not in (["program", "build"], ["program", "publish"])
            and not parts[-1].endswith("_wpftmp.csproj"))


def update():
    args = ["pwsh", "-NoProfile", "-File", str(SCRIPT), "-WorkingTree"]
    def invoke(extra):
        return subprocess.run(args + extra, cwd=ROOT, creationflags=subprocess.CREATE_NO_WINDOW, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, encoding="utf-8", errors="replace")
    if invoke(["-Check"]).returncode == 0:
        logging.info("Current")
        return True
    logging.info("Rebuilding")
    result = invoke([])
    if result.returncode:
        logging.error("%s", result.stdout[-1500:])
        return False
        logging.info("Updated %s", (OUT / "source.json").read_text(encoding="utf-8"))
    return True


def run():
    import msvcrt
    from contextlib import ExitStack
    with ExitStack() as stack:
        handle = stack.enter_context(LOCK.open("a+b"))
        handle.seek(0)
        try:
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError:
            raise SystemExit("Watcher already running")
        handle.seek(0)
        handle.truncate()
        handle.write(str(os.getpid()).encode())
        handle.flush()
        STOP.unlink(missing_ok=True)
        logging.basicConfig(level=logging.INFO, format="%(asctime)s %(message)s",
                            handlers=[RotatingFileHandler(OUT / "watch.log", maxBytes=65536,
                                                          backupCount=1, encoding="utf-8")])
        git = Path(subprocess.check_output(
            ["git", "rev-parse", "--absolute-git-dir"], cwd=ROOT, text=True).strip())
        markers = {git / "HEAD", git / "logs" / "HEAD", git / "index"}
        def accept(_, name):
            path = Path(name)
            return path in markers or (path.is_relative_to(ROOT) and relevant(str(path.relative_to(ROOT))))

        logging.info("Started pid=%s", os.getpid())
        roots = [ROOT] if git.is_relative_to(ROOT) else [ROOT, git]
        # Arm notifications before the first check. Changes during builds are queued.
        deadline = time.monotonic()
        failures = 0
        try:
            for changes in watch(*roots, watch_filter=accept, debounce=700, step=200,
                                 rust_timeout=1000, yield_on_timeout=True):
                if STOP.exists():
                    break
                if changes:
                    deadline = time.monotonic() + 6
                    failures = 0
                if deadline is None or time.monotonic() < deadline:
                    continue
                if update():
                    deadline = None
                else:
                    failures += 1
                    deadline = time.monotonic() + 15 if failures <= 2 else None
        finally:
            logging.info("Stopped")
            STOP.unlink(missing_ok=True)
            handle.truncate(0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stop", action="store_true", help="Stop after the current build")
    args = parser.parse_args()
    for directory in [ROOT / "graphify", OUT]:
        if directory.is_symlink() or directory.is_junction():
            raise SystemExit("Refusing redirected output")
    OUT.mkdir(exist_ok=True)
    if args.stop:
        STOP.touch()
    else:
        run()
