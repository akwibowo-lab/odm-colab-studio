#!/usr/bin/env python3
"""Tiruan Colab CLI untuk tes: "runtime"-nya adalah folder di samping file sesi.

File `mode` di folder itu mengatur gangguan yang ditirukan.
"""
import hashlib, json, os, shutil, subprocess, sys, time

root = os.path.dirname(sys.argv[2])
command, args = sys.argv[3], sys.argv[4:]
vm = os.path.join(root, "vm")
mode = open(os.path.join(root, "mode")).read().split() if os.path.exists(os.path.join(root, "mode")) else []


def once(name):
    """Benar hanya pada panggilan pertama."""
    try:
        os.close(os.open(os.path.join(root, "sudah-" + name), os.O_CREAT | os.O_EXCL))
        return name in mode
    except FileExistsError:
        return False


def fail(text):
    print(text)
    sys.exit(1)


def worker(job):
    result = os.path.join(job, "result")
    os.makedirs(result, exist_ok=True)

    def status(**data):
        with open(os.path.join(job, "status.json"), "w") as f:
            json.dump(data, f)

    status(state="running", stage="opensfm", progress=15)
    time.sleep(0.3)
    if "odm-gagal" in mode:
        return status(state="failed", stage="opensfm", error="foto kurang")
    files = {}
    for name, size in (("dsm.tif", 3 << 20), ("orthophoto.tif", 20 << 20)):
        data = os.urandom(size)
        with open(os.path.join(result, name), "wb") as f:
            f.write(data)
        files[name] = {"sha256": hashlib.sha256(data).hexdigest(), "bytes": size}
    with open(os.path.join(job, "log.txt"), "w") as f:
        f.write("log ODM")
    while "lama" in mode:
        time.sleep(0.1)
        if not os.path.exists(vm):
            return
    status(state="completed", stage="done", progress=100, files=files)


if command == "sessions":
    if not os.path.exists(os.path.join(root, "login")):
        print("\nTo authorize colab-cli, visit this URL in any browser:\n\n  https://accounts.google.com/o/oauth2/auth?x=1\n", file=sys.stderr)
        if input("Enter the authorization code: ").strip() != "4/kode":
            fail("invalid_grant")
        open(os.path.join(root, "login"), "w").close()
    print("[colab] No active sessions found on server.")
elif command == "new":
    if "tanpa-gpu" in mode and "--gpu" in args:
        fail(f"[colab] Backend rejected accelerator '{args[-1]}'.")
    if "l4-habis" in mode and "L4" in args:
        fail("[colab] capacity for this runtime may be temporarily unavailable; retry")
    os.makedirs(os.path.join(vm, "content"))
elif command == "usage":
    count = os.path.join(root, "usage")
    first = not os.path.exists(count)
    open(count, "w").close()
    print(f"Current balance: {98.5 if first else 96.25:.2f} compute units\nUsage rate: 0.00/hr\nActive assignments: 0")
elif command == "whoami":
    print("Auth provider: oauth2\nEmail:         nama@contoh.id")
elif command == "stop":
    if not os.path.exists(vm):
        fail("[colab] Session 'x' not found.")
    shutil.rmtree(vm)
elif not os.path.exists(vm):
    fail("[colab] Session 'x' not found.")
elif command == "upload":
    if once("unggah-putus"):
        fail("ConnectionError")
    if args[3].endswith("worker.py"):
        code = open(args[2]).read()
        compile(code, "worker", "exec")
        assert "udocker" in code
        with open(os.path.join(vm, args[3]), "w") as f:
            f.write(f"import os, sys\nos.execv(sys.executable, [sys.executable, {__file__!r}, '--config', {sys.argv[2]!r}, 'worker'])")
    else:
        shutil.copy(args[2], os.path.join(vm, args[3]))
elif command == "download":
    if not os.path.exists(os.path.join(vm, args[2])):
        fail("FileNotFoundError: File or directory not found")
    shutil.copy(os.path.join(vm, args[2]), args[3])
elif command == "worker":
    if "pasang-gagal" in mode:
        fail("udocker: pull gagal")
    jobs = os.environ["ODM_JOBS_DIR"]
    if "mati" in mode:
        with open(os.path.join(jobs, os.listdir(jobs)[0], "status.json"), "w") as f:
            json.dump(dict(state="running", stage="openmvs", progress=35), f)
        fail("Killed")
    worker(os.path.join(jobs, os.listdir(jobs)[0]))
else:
    code = sys.stdin.read()
    if "meminfo" in code and ("macet-terus" in mode or once("macet")):
        time.sleep(300)  # jawaban tidak pernah sampai
    code = code.replace("/content", os.path.join(vm, "content"))
    done = subprocess.run([sys.executable, "-c", code])
    if ("input.zip" in code or "Popen" in code) and once("jawaban-hilang"):
        fail("Connection was lost.")
    print("[colab] A new version is available")
    sys.exit(done.returncode)
