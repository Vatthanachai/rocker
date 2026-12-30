# rocker

[![CI](https://github.com/Vatthanachai/rocker/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/Vatthanachai/rocker/actions/workflows/ci.yml)

Container software แบบ Docker ที่เขียนด้วย Rust ไม่มี daemon ใช้เพื่อเรียนรู้ ไม่ใช่ production

## สถานะ

โค้ดของ M1 ครบแล้ว: `pull`, `run` แบบ foreground, `images`, `rmi`, `ps` และ `rm` root test ผ่าน 40/40 ทั้งบน kali-linux และ Ubuntu-24.04 และการตรวจด้วยมือผ่านครบ เมื่อ 2026-12-30 โค้ดของ M2a ครบแล้ว: `build` แบบ stage เดียว, `inspect` และ network ขาออกของ container รอผล root test ดูขอบเขตใน [requirement](docs/requirements/rocker-v1.md) และการออกแบบใน [design](docs/design/)

## สิ่งที่ต้องมี

- Linux หรือ WSL2 แบบ `amd64` ที่ใช้ kernel 6.8 ขึ้นไปและ cgroup v2
- `/dev/net/tun` ซึ่ง WSL2 และ Linux ทั่วไปมีอยู่แล้ว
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

- root test ของ build ผ่านใน GitHub Actions ยังไม่ได้ลองด้วยมือ
- ยังไม่รองรับ: หลาย stage, `FROM scratch`, `ADD`, `ONBUILD`, heredoc และ `RUN --mount` rocker แจ้งทุกจุดพร้อมเลขบรรทัดก่อนเริ่ม build
- ยังไม่มี cache ทุกขั้นทำใหม่ทุกครั้ง
- `HEALTHCHECK` และ `VOLUME` ถูกบันทึกลง image แต่ยังไม่มีผลตอนรัน

ข้อมูลอยู่ที่ `/var/lib/rocker` เปลี่ยนได้ด้วย environment `ROCKER_ROOT` ซึ่งต้องไม่อยู่บน drive ของ Windows

### ต่างจาก Docker

- ปิด terminal แล้ว container หยุดภายใน 12 วินาที เพราะไม่มี daemon ดูแลต่อ (`run -d` จะมาใน M3)
- ไม่มี `-t`: Ctrl+C หรือ `SIGTERM` ครั้งที่ 3 บังคับหยุด container และจบด้วย 137
- `mknod` ของ device ใน container ใช้ไม่ได้ และ image ที่มี device node เปิด device นั้นไม่ได้
- container ออกได้ด้วย TCP และ UDP บน IPv4 เท่านั้น `ping` ออกนอกและ IPv6 ใช้ไม่ได้ และยังเปิด port ให้เครื่องอื่นเรียกไม่ได้ (`-p` จะมาใน M4)
- container เข้าถึง `127.0.0.1` ของ host ไม่ได้ แต่เข้าถึง IP อื่นของ host และ LAN ได้เหมือน Docker โดยบริการบน host เห็นต้นทางเป็น IP ของ host เอง
- ทุก container ใช้ IP 10.0.2.100 และเรียกหากันตรงไม่ได้ LAN ที่ใช้ 10.0.2.0/24 เข้าถึงไม่ได้จาก container
- root ใน container ยังเป็น UID 0 ของ host และไม่มี seccomp ให้รันเฉพาะ image ที่เชื่อถือ

## ทดสอบ

GitHub Actions รัน format, clippy, test และ root test ทุกครั้งที่ push ([ci.yml](.github/workflows/ci.yml)) ยกเว้น test ที่ใช้อินเทอร์เน็ตใน `live_registry` และ `live_network` ซึ่งต้องรันเอง

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Test ที่ใช้อินเทอร์เน็ต (ไม่ต้องใช้ root แต่ `live_network` ตรวจเจ้าของไฟล์ได้เมื่อรันด้วย root เท่านั้น):

```bash
cargo test --test live_registry --test live_network -- --ignored
```

Test ที่ต้องใช้ root ให้รันเองใน terminal ตัว build ใช้ผู้ใช้ปกติ มีเพียง test binary ที่รันผ่าน `sudo`

```bash
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=sudo cargo test --test m1_root -- --ignored
```

- ใช้ข้อมูลในโฟลเดอร์ชั่วคราว ไม่แตะ `/var/lib/rocker` และลบเฉพาะ cgroup ที่ตัวเองสร้าง เหลือเพียงโฟลเดอร์ว่าง `/sys/fs/cgroup/rocker` ซึ่งหายเมื่อรีบูต
- มีหนึ่งข้อที่ลองเปิดดิสก์ของ host แบบอ่านอย่างเดียวจากใน container เพื่อยืนยันว่าถูกปฏิเสธ ไม่มีข้อใดเขียนลงดิสก์ตรง
- หนึ่งข้อใช้อินเทอร์เน็ต
- ผลที่คาด: ผ่าน 40 ข้อ ไม่มีข้อที่ล้มเหลว ผ่านทั้งบน kali-linux และ Ubuntu-24.04 เมื่อ 2026-12-30

Test ของ build (35 ข้อ) และ network (16 ข้อ) ที่ต้องใช้ root ทำงานในโฟลเดอร์ชั่วคราวแบบเดียวกันและไม่ใช้อินเทอร์เน็ต ผ่านใน GitHub Actions แล้ว ยกเว้น `nothing_on_the_host_changes` ที่แก้ test แล้วรอผลรอบใหม่

```bash
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=sudo cargo test --test m2a_root --test network_root -- --ignored
```

`rocker-userns` เป็น binary สำหรับ test เท่านั้น
