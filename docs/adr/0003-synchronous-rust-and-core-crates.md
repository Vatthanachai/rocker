# ADR-0003: ใช้ Rust แบบ sync และเรียก kernel ผ่าน rustix

สถานะ: อนุมัติแล้ว
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: A2, REQ-001, REQ-002, [design M1](../design/rocker-m1.md)

## บริบท

งานหลักคือ syscall, รอ process และคัดลอก stream จำนวนน้อย มีเฉพาะการดาวน์โหลดที่ได้ประโยชน์จาก async และการ clone ใน process ที่มีหลาย thread ทำได้จำกัดก่อน `exec`

## ทางเลือก

| เรื่อง | ทางเลือก | สรุป |
|---|---|---|
| รูปแบบ | **sync + thread** / tokio | tokio เพิ่ม worker thread และ dependency โดย M1 ไม่ได้ประโยชน์ |
| registry | **`ureq` + client เขียนเอง** / `oci-client` 0.20.0 | `oci-client` ยังดูแลอยู่และครบกว่า แต่ใช้ tokio + reqwest ส่วนที่ต้องใช้มีแค่ token, manifest และ blob |
| syscall | **`rustix`** / `nix` 0.32.0 | `rustix` มี `fsopen`, `move_mount`, `openat2`, pidfd และ xattr ครบ |
| ชนิดข้อมูล OCI | **struct ของเราเอง** / `oci-spec` 0.10.0 | ต้องอ่าน field ของ Docker ที่อยู่นอก OCI เช่น `Healthcheck`, `OnBuild`, `Shell` |
| แตก tar | **`tar` อ่านรายการ + ตัวเขียนของเรา** / `Entry::unpack_in` | ต้องแปลง whiteout และคุม symlink เอง และ `unpack_in` เคยมีช่องโหว่ [RUSTSEC-2026-0067](https://rustsec.org/advisories/RUSTSEC-2026-0067) |

## สิ่งที่เลือก

เวอร์ชันจาก crates.io เมื่อ 2026-12-30

| Crate | เวอร์ชัน | ออกเมื่อ | ใช้ทำอะไร |
|---|---|---|---|
| `clap` (derive) | 4.6.10 | 2026-11 | CLI |
| `rustix` | 1.1.7 | 2026-12 | syscall |
| `libc` | 0.2.192 | 2026-12 | `clone3`, `execve`, `mount_setattr`, `signalfd` และ `sigaction` ที่ `rustix` ไม่มี API สาธารณะให้ใช้ |
| `ureq` (ปิด default, เปิด `rustls`) | 3.6.1 | 2026-12 | HTTPS ปิด `gzip` เพื่อให้ได้ bytes เดิมไปตรวจ digest |
| `serde`, `serde_json` | 1.x, 1.0.157 | 2026-12 | JSON |
| `sha2` | 0.11.3 | 2026-11 | digest |
| `tar` (ปิด default) | 0.4.47 | 2026-12 | อ่าน tar; ต้องไม่ต่ำกว่า 0.4.45 ([RUSTSEC-2026-0068](https://rustsec.org/advisories/RUSTSEC-2026-0068)) |
| `flate2` | 1.2.0 | 2026-12 | gzip |
| `ruzstd` | 0.9.1 | 2026-10 | คลาย zstd ด้วย Rust ล้วน |
| `jiff` (เปิด `serde`) | 1.1.1 | 2026-12 | เวลา |
| `thiserror` | 2.0.27 | 2026-12 | error |
| `tempfile` (dev) | 3.27.0 | 2026-03 | test |

แก้ไขระหว่างทำขั้นที่ 7 ของ design M1: ฉบับที่อนุมัติมี `signal-hook` 0.4.7 ด้วย แต่ไม่ได้เพิ่ม เพราะ `signalfd` ผ่าน `libc` รอรวมกับ pidfd ด้วย `poll` ได้โดยตรง

ล็อกไฟล์ใช้ `std::fs::File::lock` (Rust 1.89 ขึ้นไป) ไม่ต้องเพิ่ม crate

## ผลที่ตามมา

- `unsafe` จำกัดอยู่ใน module เดียว (`sys`)
- ต้องดูแล protocol ของ registry เอง โดยเฉพาะ challenge ของแต่ละเจ้า
- `ureq` + `rustls` ใช้ `aws-lc-rs` จึงต้องมี C compiler ตอน build ลอง build ผ่านแล้วทั้งสอง distro
- ถ้าภายหลังต้องใช้ async ให้จำกัดใน `registry` เพราะส่วนอื่นเรียกผ่าน function แบบ sync
