# rocker

Container software แบบ Docker ที่เขียนด้วย Rust ไม่มี daemon ใช้เพื่อเรียนรู้ ไม่ใช่ production

## สถานะ

อยู่ระหว่างทำ M1 ตอนนี้ใช้ได้เพียง `rocker pull <image>` ยังรัน container ไม่ได้ ดูขอบเขตใน [requirement](docs/requirements/rocker-v1.md) และแผนใน [design](docs/design/rocker-m1.md)

## สิ่งที่ต้องมี

- Linux หรือ WSL2 แบบ `amd64`
- Rust 1.100 ขึ้นไป และ C compiler (`gcc` หรือ `clang`)

## Build

ใน WSL2 ให้วางผลการ build ไว้บน filesystem ของ Linux เพราะ `/mnt/<drive>` ช้า รันทุกคำสั่งจากโฟลเดอร์ของ repo

```bash
export CARGO_TARGET_DIR=$HOME/.cache/rocker-target
cargo build
$CARGO_TARGET_DIR/debug/rocker --help
```

`rocker pull` ต้องใช้สิทธิ์ root และเก็บข้อมูลที่ `/var/lib/rocker` เปลี่ยนที่เก็บได้ด้วย environment `ROCKER_ROOT` ซึ่งต้องไม่อยู่บน drive ของ Windows

## ทดสอบ

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Test ที่ต่อ registry จริง (ใช้อินเทอร์เน็ต ไม่ต้องใช้ root):

```bash
cargo test --test live_registry -- --ignored
```

Test ที่ต้องใช้ root ให้รันเองใน terminal ตัว build ใช้ผู้ใช้ปกติ มีเพียง test binary ที่รันผ่าน `sudo` ใช้ข้อมูลในโฟลเดอร์ชั่วคราว ไม่แตะ `/var/lib/rocker` และมีหนึ่งข้อที่ใช้อินเทอร์เน็ต ผู้ใช้รันผ่านครบ 4 ข้อทั้งบน kali-linux และ Ubuntu-24.04 เมื่อ 2026-12-30

```bash
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=sudo cargo test --test m1_root -- --ignored --test-threads=1
```
