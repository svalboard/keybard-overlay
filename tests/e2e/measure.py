"""Start-up time and memory of this app beside the Python Overlay, measured the same way.

    python tests/e2e/measure.py <keybard-overlay.exe> [<python.exe with PySide6> <overlay-host folder>]

Both run with real windows parked off-screen, no boards, their own data folder and port, and
the same Keybard web build (dist/web). Start-up is from starting the process until the
overlay page has loaded. Memory is read ten seconds later, over the whole process tree
(the app and its browser processes): private bytes, which is what the processes alone hold,
and working set, which counts shared pages once per process.
"""
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import psutil

ROOT = Path(__file__).resolve().parents[2]
LOADED = '[startup] overlay page loaded'


def free_port():
    import socket
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def run_once(command, env, settle):
    data = Path(tempfile.mkdtemp(prefix='kbo-measure-'))
    log_path = data / 'log.txt'
    command = [c.replace('{data}', str(data)).replace('{port}', str(free_port())) for c in command]
    with open(log_path, 'w') as log:
        started = time.perf_counter()
        process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT, env=env)
        loaded = None
        try:
            while time.perf_counter() - started < 60:
                if LOADED in log_path.read_text(errors='replace'):
                    loaded = time.perf_counter() - started
                    break
                if process.poll() is not None: raise RuntimeError(log_path.read_text(errors='replace'))
                time.sleep(0.005)
            if loaded is None: raise TimeoutError(log_path.read_text(errors='replace'))
            memory = None
            if settle:
                time.sleep(settle)
                tree = [psutil.Process(process.pid)] + psutil.Process(process.pid).children(recursive=True)
                infos = [p.memory_info() for p in tree]
                memory = dict(processes=len(tree), private=sum(i.private for i in infos) / 1e6, working_set=sum(i.rss for i in infos) / 1e6)
            return loaded, memory
        finally:
            for child in psutil.Process(process.pid).children(recursive=True) if process.poll() is None else []:
                try: child.kill()
                except psutil.Error: pass
            if process.poll() is None: process.kill()
            process.wait(10)
            time.sleep(0.5)
            shutil.rmtree(data, ignore_errors=True)


def measure(name, command, env, runs=5):
    run_once(command, env, 0)  # warm the file cache; not counted
    times = [run_once(command, env, 0)[0] for _ in range(runs)]
    _, memory = run_once(command, env, 10)
    result = dict(name=name, startup_s=[round(t, 2) for t in times], startup_median_s=round(statistics.median(times), 2),
                  processes=memory['processes'], private_mb=round(memory['private']), working_set_mb=round(memory['working_set']))
    print(json.dumps(result), flush=True)
    return result


def main():
    exe = sys.argv[1]
    results = [measure('Keybard Overlay (Tauri)', [exe, '--port', '{port}', '--data-dir', '{data}', '--only-serial', 'none', '--offscreen', '--no-open'], dict(os.environ))]
    if len(sys.argv) > 3:
        python, source = sys.argv[2], sys.argv[3]
        wrapper = str(Path(__file__).with_name('python_overlay.py'))
        results.append(measure('Python Overlay', [python, wrapper, source, '{data}', '--port', '{port}', '--no-open', '--assets', str(ROOT / 'dist' / 'web')],
                               dict(os.environ, KBO_REAL_WINDOWS='1')))
    print(json.dumps(results, indent=2))


if __name__ == '__main__': main()
