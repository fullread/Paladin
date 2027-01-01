"""Run Paladin's file read/write release check in the stock TempleOS guest."""

import argparse
import json
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path


SEED = b"from Paladin"
RESULT = b"TempleOS read: from Paladin"
# The stock kernel accepts a literal tilde as a filename.
GUEST_FILE = "/Home/QA/~"
GUEST_CHECK = f"""U0 PaladinGuestCheck()
{{
  I64 n=0;
  U8 *f="C:{GUEST_FILE}", *p=FileRead(f,&n);
  if (p && n=={len(SEED)} && !MemCmp(p,"{SEED.decode()}",n)) {{
    FileWrite(f,"{RESULT.decode()}",{len(RESULT)});
    OutU8(0xE9,0xF2);
  }} else
    OutU8(0xE9,0xF3);
  Free(p);
}}
"""


def run_cli(executable, *args):
    return subprocess.run(
        [executable, *args], stdout=subprocess.PIPE, check=True, timeout=120
    ).stdout


def check_image(cli, disk, expected):
    args = ("--image", disk)
    report = json.loads(run_cli(cli, *args, "verify", "--json"))
    if not report["ok"] or report["issue_count"]:
        raise RuntimeError(f"paladinfs verify reported {report}")
    contents = run_cli(cli, *args, "cat", GUEST_FILE)
    if contents != expected:
        raise RuntimeError(f"{GUEST_FILE} contained {contents!r}, expected {expected!r}")


def build_disk(cli, template, work):
    payload = work / "payload"
    payload.mkdir()
    (payload / Path(GUEST_FILE).name).write_bytes(SEED)
    (payload / "Check.HC").write_bytes(GUEST_CHECK.encode("ascii"))
    recipe = work / "build.json"
    recipe.write_text(json.dumps({
        "template": str(template), "capacity_mib": 32,
        "project_folder": "payload", "destination": "/Home/QA",
    }), encoding="utf-8")
    disk = work / "data.img"
    run_cli(cli, "build-iso", recipe, disk)

    # The generated ISO is attached as an IDE disk. Give TempleOS a primary
    # partition pointing at its embedded RedSea volume in the ISO system area.
    volumes = json.loads(run_cli(cli, "--image", disk, "volumes", "--json"))
    if (
        not isinstance(volumes, list)
        or len(volumes) != 1
        or not isinstance(volumes[0], dict)
        or volumes[0].get("offset") != 88 * 512
        or volumes[0].get("size") != 32 * 1024 * 1024
    ):
        raise RuntimeError(f"unexpected generated volume layout: {volumes}")
    with disk.open("r+b") as image:
        image.seek(446)
        image.write(struct.pack("<B3xB3xII", 0, 0x88, 88, 65536))
        image.seek(510)
        image.write(b"\x55\xaa")
    return disk


def prompt_visible(screenshot, font, message):
    # The stock installer renders its questions as 8x8 blue-on-white glyphs.
    # Match the eight scanlines anywhere in QEMU's screen, independent of layout.
    with screenshot.open("rb") as ppm:
        if ppm.readline().strip() != b"P6":
            raise RuntimeError("expected a QEMU PPM screenshot")
        width, _ = map(int, ppm.readline().split())
        if ppm.readline().strip() != b"255":
            raise RuntimeError("unexpected QEMU color depth")
        red = ppm.read()[::3]
    rows = [
        bytes(0 if font[ord(c)] & (1 << (8 * row + x)) else 255
              for c in message for x in range(8))
        for row in range(8)
    ]
    for match in re.finditer(re.escape(rows[0]), red):
        pos = match.start()
        if all(red[pos + y * width:pos + y * width + len(row)] == row
               for y, row in enumerate(rows)):
            return True
    return False


def run_guest(qemu, template, disk, work, timeout, font):
    deadline = time.monotonic() + timeout
    debug = work / "guest.debug"

    def remaining():
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("TempleOS guest timed out")
        return left

    with socket.socket() as listener, (work / "qemu.log").open("w+b") as log:
        # The monitor connects to this loopback listener. The temporary image
        # is the only writable disk attached to the guest.
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]
        # QEMU's -drive option escapes a literal comma by doubling it.
        stock = str(template).replace(",", ",,")
        vm = subprocess.Popen([
            qemu, "-machine", "pc,accel=tcg", "-m", "512", "-smp", "2",
            "-boot", "order=d", "-nic", "none", "-display", "none",
            "-drive", f"file={disk.name},format=raw,if=ide,index=0,cache=writethrough",
            "-drive", f"file={stock},format=raw,if=ide,index=2,media=cdrom,readonly=on",
            "-qmp", f"tcp:127.0.0.1:{port},server=off",
            "-debugcon", "file:guest.debug", "-global", "isa-debugcon.iobase=0xe9",
        ], cwd=work, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log)
        try:
            listener.settimeout(min(10, remaining()))
            monitor, _ = listener.accept()
            with monitor, monitor.makefile("rb") as replies:
                def reply():
                    monitor.settimeout(remaining())
                    line = replies.readline()
                    if not line:
                        raise RuntimeError("QEMU monitor closed")
                    return json.loads(line)

                def command(name, arguments=None):
                    message = {"execute": name}
                    if arguments is not None:
                        message["arguments"] = arguments
                    monitor.sendall(json.dumps(message).encode() + b"\n")
                    if name == "quit":
                        return
                    while True:
                        response = reply()
                        if "error" in response:
                            raise RuntimeError(f"QEMU {name}: {response['error']}")
                        if "return" in response:
                            return

                def key(code):
                    keys = [{"type": "qcode", "data": k} for k in code.split("-")]
                    command("send-key", {"keys": keys, "hold-time": 24})
                    time.sleep(0.065)

                def type_line(line):
                    punctuation = {
                        "#": "shift-3", '"': "shift-apostrophe", ":": "shift-semicolon",
                        "/": "slash", ";": "semicolon", ".": "dot", " ": "spc",
                        "(": "shift-9", ")": "shift-0", ",": "comma",
                    }
                    for char in line:
                        key(punctuation.get(char, "shift-" + char.lower() if char.isupper() else char))
                    key("ret")

                if "QMP" not in reply():
                    raise RuntimeError("missing QEMU monitor greeting")
                command("qmp_capabilities")
                for question in ("Install onto hard drive", "Take Tour"):
                    while True:
                        command("screendump", {"filename": "guest.ppm"})
                        if prompt_visible(work / "guest.ppm", font, question):
                            break
                        time.sleep(min(0.5, remaining()))
                    key("n")
                while b"\xf1" not in debug.read_bytes():
                    type_line("OutU8(0xE9,0xF1);")
                    time.sleep(min(1, remaining()))

                type_line("MountIDEAuto;OutU8(0xE9,0xF4);")
                while b"\xf4" not in debug.read_bytes():
                    time.sleep(min(0.25, remaining()))
                type_line('#include "C:/Home/QA/Check.HC"')
                type_line("PaladinGuestCheck;")
                while True:
                    markers = debug.read_bytes()
                    if b"\xf3" in markers:
                        raise RuntimeError("TempleOS could not read the expected seed bytes")
                    if b"\xf2" in markers:
                        break
                    time.sleep(min(0.25, remaining()))
                command("quit")
            if vm.wait(timeout=remaining()) != 0:
                raise RuntimeError("QEMU exited unsuccessfully")
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait()
            log.seek(0)
            diagnostics = log.read().decode(errors="replace").strip()
            if diagnostics:
                print(diagnostics, file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("template", type=Path, help="stock TempleOS 5.03 distribution ISO")
    parser.add_argument("--paladinfs", default="paladinfs", help="Paladin CLI executable")
    parser.add_argument("--qemu", default="qemu-system-x86_64", help="QEMU x86-64 executable")
    parser.add_argument("--timeout", type=int, default=120, help="guest timeout in seconds")
    args = parser.parse_args()
    cli, qemu = shutil.which(args.paladinfs), shutil.which(args.qemu)
    if not cli or not qemu:
        parser.error("supply available executables with --paladinfs and --qemu")
    if not args.template.is_file() or args.timeout <= 0:
        parser.error("supply a stock ISO file and a positive timeout")
    template = args.template.resolve()
    with tempfile.TemporaryDirectory(prefix="paladin-templeos-") as temp:
        work = Path(temp)
        disk = build_disk(cli, template, work)
        check_image(cli, disk, SEED)
        source = run_cli(cli, "--image", template, "cat", "/Kernel/FontStd.HC.Z", "--decompress")
        font = [int(glyph, 16) for glyph in re.findall(rb"0x[0-9a-fA-F]{16}", source)]
        if len(font) != 256:
            raise RuntimeError("could not read the stock TempleOS font")
        run_guest(Path(qemu).resolve(), template, disk, work, args.timeout, font)
        check_image(cli, disk, RESULT)
    print("TempleOS read the Paladin seed and wrote the expected bytes. Both image checks passed.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.SubprocessError, ValueError, RuntimeError) as error:
        sys.exit(str(error))
