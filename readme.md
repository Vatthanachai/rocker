# rocker

[![CI](https://github.com/Vatthanachai/rocker/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/Vatthanachai/rocker/actions/workflows/ci.yml)

Container software แบบ Docker ที่เขียนด้วย Rust ไม่มี daemon ใช้เพื่อเรียนรู้ ไม่ใช่ production

## สถานะ

โค้ดของ M1 ครบแล้ว: `pull`, `run` แบบ foreground, `images`, `rmi`, `ps` และ `rm` root test ผ่าน 40/40 ทั้งบน kali-linux และ Ubuntu-24.04 และการตรวจด้วยมือผ่านครบ เมื่อ 2026-12-30 กำลังทำ M2a: มี `build` แบบ stage เดียวและ `inspect` แล้ว แต่ยังไม่มี network ใน container คำสั่ง `RUN` ที่ต้องใช้อินเทอร์เน็ตจึงยังไม่สำเร็จ ดูขอบเขตใน [requirement](docs/requirements/rocker-v1.md) และการออกแบบใน [design](docs/design/)

## สิ่งที่ต้องมี

- Linux หรือ WSL2 แบบ `amd64` ที่ใช้ kernel 6.8 ขึ้นไปและ cgroup v2
- Rust 1.100 ขึ้นไป และ C compiler (`gcc` หรือ `clang`)

## Build

ใน WSL2 ให้วางผลการ build ไว้บน filesystem ของ Linux เพราะ `/mnt/<drive>` ช้า รันทุกคำสั่งจากโฟลเดอร์ของ repo

```bash
export CARGO_TARGET_DIR=$HOME/.cache/rocker-target
cargo build
$CARGO_TARGET_DIR/debug/rocker --help
```

## ใช้งาน

ทุกคำสั่งต้องใช้สิทธิ์ root ยกเว้น `--help` และ `--version` เรียกผ่าน `sudo` ด้วย path เต็มของ binary ที่ build ไว้ ตัวอย่าง:

| คำสั่ง | ผล |
|---|---|
| `rocker pull alpine:3.22` | ดาวน์โหลด image |
| `rocker run --rm -it alpine:3.22 sh` | เปิด shell ใน container แล้วลบ container เมื่อจบ |
| `rocker run --name web -e A=1 -w /tmp -u nobody alpine:3.22 env` | รันคำสั่งโดยกำหนดค่าต่างๆ |
| `rocker images`, `rocker rmi alpine:3.22` | ดูและลบ image |
| `rocker ps -a`, `rocker rm web`, `rocker rm -f web` | ดูและลบ container |

`rocker run` จบด้วย exit code ของคำสั่งใน container หรือ 125 เมื่อ rocker เองล้มเหลว, 126 เมื่อเรียกคำสั่งไม่ได้ และ 127 เมื่อไม่พบคำสั่ง

### Build image

| คำสั่ง | ผล |
|---|---|
| `rocker build -t app:1 .` | build จาก `Dockerfile` ในโฟลเดอร์ปัจจุบัน |
| `rocker build -t app:1 -f other/Dockerfile --build-arg V=2 .` | ใช้ Dockerfile อื่นและกำหนดค่า `ARG` |
| `rocker inspect app:1` | ดูข้อมูลของ image หรือ container เป็น JSON |

- ทดสอบแล้วใน user namespace ยังไม่ได้ลองด้วย root จริง
- `RUN` ยังไม่มี network จึงติดตั้ง package ไม่ได้
- ยังไม่รองรับ: หลาย stage, `FROM scratch`, `ADD`, `ONBUILD`, heredoc และ `RUN --mount` rocker แจ้งทุกจุดพร้อมเลขบรรทัดก่อนเริ่ม build
- ยังไม่มี cache ทุกขั้นทำใหม่ทุกครั้ง
- `HEALTHCHECK` และ `VOLUME` ถูกบันทึกลง image แต่ยังไม่มีผลตอนรัน

ข้อมูลอยู่ที่ `/var/lib/rocker` เปลี่ยนได้ด้วย environment `ROCKER_ROOT` ซึ่งต้องไม่อยู่บน drive ของ Windows

### ต่างจาก Docker

- ปิด terminal แล้ว container หยุดภายใน 12 วินาที เพราะไม่มี daemon ดูแลต่อ (`run -d` จะมาใน M3)
- ไม่มี `-t`: Ctrl+C หรือ `SIGTERM` ครั้งที่ 3 บังคับหยุด container และจบด้วย 137
- `mknod` ของ device ใน container ใช้ไม่ได้ และ image ที่มี device node เปิด device นั้นไม่ได้
- ยังไม่มี network ใน container
- root ใน container ยังเป็น UID 0 ของ host และไม่มี seccomp ให้รันเฉพาะ image ที่เชื่อถือ

## ทดสอบ

GitHub Actions รัน format, clippy, test และ root test ทุกครั้งที่ push ([ci.yml](.github/workflows/ci.yml)) ยกเว้น test ที่ต่อ registry จริงใน `live_registry` ซึ่งต้องรันเอง

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Test ที่ต่อ registry จริง (ใช้อินเทอร์เน็ต ไม่ต้องใช้ root):

```bash
cargo test --test live_registry -- --ignored
```

Test ที่ต้องใช้ root ให้รันเองใน terminal ตัว build ใช้ผู้ใช้ปกติ มีเพียง test binary ที่รันผ่าน `sudo`

```bash
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=sudo cargo test --test m1_root -- --ignored
```

- ใช้ข้อมูลในโฟลเดอร์ชั่วคราว ไม่แตะ `/var/lib/rocker` และลบเฉพาะ cgroup ที่ตัวเองสร้าง เหลือเพียงโฟลเดอร์ว่าง `/sys/fs/cgroup/rocker` ซึ่งหายเมื่อรีบูต
- มีหนึ่งข้อที่ลองเปิดดิสก์ของ host แบบอ่านอย่างเดียวจากใน container เพื่อยืนยันว่าถูกปฏิเสธ ไม่มีข้อใดเขียนลงดิสก์ตรง
- หนึ่งข้อใช้อินเทอร์เน็ต
- ผลที่คาด: ผ่าน 40 ข้อ ไม่มีข้อที่ล้มเหลว ผ่านทั้งบน kali-linux และ Ubuntu-24.04 เมื่อ 2026-12-30

Test ของ build ที่ต้องใช้ root มี 30 ข้อ ทำงานในโฟลเดอร์ชั่วคราวแบบเดียวกันและไม่ใช้อินเทอร์เน็ต ยังไม่ได้รัน

```bash
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=sudo cargo test --test m2a_root -- --ignored
```

`rocker-userns` เป็น binary สำหรับ test เท่านั้น
