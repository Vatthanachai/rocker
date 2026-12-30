# rocker M1: ดึงและรัน image

สถานะ: อนุมัติแล้ว
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: [requirement](../requirements/rocker-v1.md) REQ-001 ถึง REQ-005 และ REQ-018, [ADR-0001](../adr/0001-supervisor-per-container-without-daemon.md), [ADR-0002](../adr/0002-overlayfs-and-uncompressed-layer-store.md), [ADR-0003](../adr/0003-synchronous-rust-and-core-crates.md)

ความคืบหน้า: มีโค้ดครบทุกขั้นของ[ลำดับลงมือทำ](#ลำดับลงมือทำ) AC ระดับ 3 ของขั้นที่ 5-11 รอผู้ใช้รันด้วย root ([รายละเอียด](#สิ่งที่พิสูจน์แล้วและยังไม่พิสูจน์))

## ภาพรวม

`rocker` เป็น binary เดียว ทำงานได้สองบทบาท

- **CLI/supervisor**: รับคำสั่ง จัดการ store และดูแล container จนจบ
- **init** (คำสั่งภายใน `__init`): PID 1 ใน namespace ใหม่ เตรียม rootfs แล้ว `execve` เป็นคำสั่งของผู้ใช้

```mermaid
flowchart LR
  CLI[cli] --> ENG[engine]
  ENG --> REG[registry]
  ENG --> ST[store]
  ENG --> SUP[runtime::supervisor]
  SUP -- clone3 + exec ตัวเอง --> INIT[runtime::init]
  INIT -- execve --> APP[คำสั่งของผู้ใช้]
  REG --> NET[(registry)]
  ST --> DISK[(/var/lib/rocker)]
```

## โครงสร้าง crate

หนึ่ง package มี `lib` กับ `bin` (`main.rs` เรียก `lib` อย่างเดียว) ยังไม่แยก workspace เพราะไม่มีผู้ใช้ร่วม

| Module | หน้าที่ |
|---|---|
| `cli` | นิยามคำสั่งด้วย `clap`, จัดรูปผลลัพธ์, แปลง error เป็น exit code |
| `engine` | ประกอบขั้นตอนของแต่ละคำสั่ง: `pull`, `run`, `images`, `ps`, `rm`, `rmi` |
| `reference` | แยกชื่อ image เช่น `alpine` เป็น `docker.io/library/alpine:latest` |
| `registry` | token, manifest, blob, เลือก platform |
| `store` | ล็อก, image, container, การลบสิ่งที่ไม่มีใครอ้าง |
| `store::unpack` | แตก layer อย่างปลอดภัย |
| `image` | ค่าใน config ของ image ที่ใช้ตอนรัน |
| `privilege` | แยก root จริงกับ user namespace ของ test |
| `runtime::preflight` | ตรวจความสามารถของ host |
| `runtime::supervisor` | clone, stdio/TTY, signal, รอผล, เก็บกวาด |
| `runtime::terminal` | raw mode และขนาดของ terminal ของผู้ใช้ |
| `runtime::channel` | ข้อความระหว่าง supervisor กับ init |
| `runtime::init` | ลำดับเตรียมตัวของ PID 1, ลดสิทธิ์, `execve` |
| `runtime::rootfs` | mount, `pivot_root` |
| `runtime::user` | หา user จาก `/etc/passwd` และ `/etc/group` |
| `runtime::cgroup` | สร้าง ฆ่า และลบ cgroup |
| `digest` | digest แบบ `sha256:` และ reader ที่คิด digest ระหว่างอ่าน |
| `store::compression` | คลาย gzip และ zstd โดยดูจากเนื้อหา |
| `sys` | ที่เดียวที่มี `unsafe`: `clone3`, `execve`, `mount_setattr`, `signalfd`, `sigaction` |

`store` และ `registry` ไม่รู้จัก `runtime`; `runtime` ไม่รู้จัก `store` รับ path และ spec จาก `engine` นอก Linux ให้ `compile_error!` พร้อมข้อความว่าให้ build ใน WSL2 (A1)

## ข้อมูลบนดิสก์

ราก: `/var/lib/rocker` โหมด `0700 root` เปลี่ยนได้ด้วย environment `ROCKER_ROOT` (ใช้แยกข้อมูลของ test) โหมด `0700` สำคัญ เพราะ layer มีไฟล์ setuid ที่ผู้ใช้อื่นบน host ต้องเรียกไม่ได้

```text
/var/lib/rocker/
  format                      เลขรุ่นของโครงสร้าง ("1")
  lock                        store lock
  refs.json                   ชื่อเต็ม -> image ID
  images/<image-id>/
    config.json               bytes เดิมจาก registry
    manifest.json             bytes เดิมจาก registry
    meta.json                 diffID ตามลำดับ, ขนาด, เวลา pull
  layers/<diffID>/
    diff/                     เนื้อหารูปแบบ overlayfs
    meta.json                 ขนาดหลังแตก
  containers/<container-id>/
    config.json               ค่าที่รวมแล้วตอนสร้าง ไม่แก้อีก
    state.json                สถานะ
    lock                      supervisor lock
    upper/ work/ rootfs/      rootfs เป็น mountpoint ว่างเมื่อมองจาก host
  tmp/<random>/               งานที่ยังไม่เสร็จ มี lock ของตัวเอง
```

- image ID คือ SHA-256 ของ config ส่วน container ID สุ่ม 32 byte แสดง 12 ตัวแรก
- `config.json` ของ container เก็บทุกค่าที่ต้องใช้รันซ้ำ: image ID, layer, argv, env, working dir, user, hostname, `tty`, `stdin`, `auto_remove`, ชื่อ และเวลาสร้าง
- `state.json`: `status` (`created` | `running` | `exited`), `started_at`, `finished_at`, `exit_code`
- เขียน JSON แบบไฟล์ชั่วคราว, `fsync`, `rename`, `fsync` โฟลเดอร์ จึงไม่มีไฟล์ครึ่งเดียว
- `upper/` คัดลอก owner และ mode จากรากของ layer บนสุด เพราะ overlayfs ใช้ค่าของชั้นบนเป็นค่าของ `/`
- ราก `ROCKER_ROOT` ที่มีข้อมูลอื่นอยู่ก่อน, มีเลข `format` ที่ไม่รู้จัก หรืออยู่บน 9p ให้ล้มเหลวโดยไม่แก้อะไร
- ถ้า `state.json` เสีย ให้ `ps` เตือนทาง stderr แล้วแสดงรายการอื่นต่อ และ `rm` ด้วย ID ยังทำได้

## การล็อก

มีสองชนิด ใช้ `flock` ทั้งคู่ kernel ปลดให้เมื่อ process ตายหรือเครื่องรีบูต

| ล็อก | ใครถือ | ช่วงเวลา |
|---|---|---|
| store lock | ผู้ที่อ่านหรือแก้ `refs`, `images`, `layers`, รายชื่อ container | สั้น ห้ามถือระหว่างดาวน์โหลด แตก layer หรือรอ process |
| supervisor lock | supervisor ของ container นั้น | ตั้งแต่สร้างจนเก็บกวาดเสร็จ |

กติกา

1. supervisor ถือ supervisor lock แล้วรอ store lock ได้
2. ผู้อื่นแตะ supervisor lock ได้เฉพาะแบบ `try_lock` ขณะถือ store lock จึงไม่เกิด deadlock และไม่มีใครเห็นการลองล็อกของกันเองเป็น "กำลังรัน"
3. การสร้าง container ล็อก supervisor lock ก่อน `rename` จาก `tmp/` เข้า `containers/` คนอื่นจึงไม่เห็น container ที่ยังไม่มีผู้ดูแล
4. การลบ คือ `rename` เข้า `tmp/` ขณะถือ store lock แล้วค่อยลบไฟล์หลังปล่อยล็อก

## Flow: pull

1. แยกชื่อ image; ไม่มี tag ใช้ `latest`; รองรับ `name@sha256:...`
2. ขอ manifest เมื่อได้ 401 ให้อ่าน `WWW-Authenticate` แบบ Bearer ขอ token แบบไม่ระบุตัวตน แล้วลองใหม่หนึ่งครั้ง ใช้ `realm`, `service` และ `scope` ตามที่ registry ให้มา
3. ถ้าเป็น index เลือก `linux/amd64` ถ้าเป็น manifest เดี่ยวให้ตรวจ `os` และ `architecture` ใน config รองรับทั้ง media type ของ OCI และ Docker schema 2
4. ตรวจ digest ของ manifest (รวม header `Docker-Content-Digest` เมื่อ pull ด้วย tag) และ config เทียบจำนวน `layers` กับ `rootfs.diff_ids`
5. สร้าง `tmp/<random>/` (ภายใต้ store lock สั้นๆ) แล้วทำทีละ layer ที่ยังไม่มีใน `layers/`:
   ดาวน์โหลดลงไฟล์พร้อมคิด digest และจำกัดขนาดตาม descriptor, ตรวจ digest, แตกไฟล์พร้อมคิด diffID, ตรวจ diffID
6. `syncfs` แล้วถือ store lock: ย้าย layer ที่ยังไม่มี, สร้าง `images/<id>`, แก้ `refs.json` เป็นขั้นสุดท้าย
7. ถ้า layer ที่ขั้น 5 เห็นว่ามีอยู่ถูกลบไปก่อนขั้น 6 ให้ปล่อยล็อกแล้วดาวน์โหลดเฉพาะส่วนนั้น

ผลคือ image ปรากฏครบหรือไม่ปรากฏเลย (AC-001-4, AC-001-5, AC-001-6) การ pull ซ้ำหลังถูกขัดจังหวะเริ่มดาวน์โหลดใหม่ ไม่ต่อจากเดิม ถ้า tag ย้ายไป image ใหม่ image เดิมยังอยู่แบบไม่มีชื่อ

HTTP

- ไม่ส่ง `Authorization` ตาม redirect (ค่าเริ่มต้นของ `ureq`) เพราะ blob ของ Docker Hub ถูกส่งต่อไป CDN
- ทำรวมไม่เกิน 3 ครั้งเฉพาะ network error และ 5xx; 429 ล้มเหลวทันทีพร้อมบอกว่าเป็น rate limit และแสดง `Retry-After` ถ้ามี ทั้งจาก registry และ token server
- Docker Hub ตอบ 401 เมื่อไม่มี repository และ 404 เมื่อไม่มี tag ข้อความต้องไม่ฟันธงว่า "ต้อง login"
- ใช้ HTTP ธรรมดาเฉพาะ registry ที่เป็น loopback (`localhost`, `127.0.0.0/8`) ซึ่ง test ใช้กับ registry จำลอง

## การแตก layer อย่างปลอดภัย

layer ถือเป็นข้อมูลที่ไม่น่าเชื่อถือ และแตกด้วยสิทธิ์ root ใช้ crate `tar` อ่านรายการเท่านั้น ส่วนการเขียนไฟล์ทำเองผ่าน file descriptor ของ `diff/`

1. **Path**: ตัด `/` นำหน้าและ `.` ถ้ามี `..`, NUL หรือชื่อว่าง ให้ล้มเหลวทั้ง layer
2. **โฟลเดอร์แม่**: เปิดด้วย `openat2` แบบ `RESOLVE_IN_ROOT | RESOLVE_NO_MAGICLINKS` symlink แบบ absolute จึงตีความเทียบราก layer ไม่ใช่ host
3. **ส่วนสุดท้ายของ path**: ใช้ syscall ตระกูล `*at` แบบไม่ตาม symlink ถ้ามีของเดิมให้ลบก่อน ยกเว้นโฟลเดอร์ทับโฟลเดอร์
4. **Hard link**: หาต้นทางด้วยกติกาข้อ 1-2 และ link โดยไม่ตาม symlink
5. **Metadata**: ตั้งตามลำดับ owner, mode, xattr, mtime เพราะ `chown` ล้าง setuid และ file capability ส่วน mtime ของโฟลเดอร์ตั้งท้ายสุด
6. **xattr**: ไม่รับ `trusted.*` จาก tar เพราะ `trusted.overlay.*` เปลี่ยนความหมายของ overlay ได้ รับ `security.capability` และ `user.*`
7. **ชนิดไฟล์อื่น**: FIFO และ device สร้างตามจริง ยกเว้น device 0/0 ที่ให้ล้มเหลวเพราะเท่ากับ whiteout ชนิดที่ไม่รู้จักให้ล้มเหลว
8. **ID และ PAX**: UID/GID ที่เกิน 32 bit และ PAX ที่ผิดรูปให้ล้มเหลว

ข้อจำกัดที่รู้: crate `tar` แยก PAX record ด้วยการขึ้นบรรทัดใหม่ layer ที่มี xattr เป็น binary ซึ่งมี byte `0x0a` จึงถูกปฏิเสธทั้ง layer (ไม่ข้ามแบบเงียบ) และยังไม่จำกัดขนาดหลังคลาย layer ที่จงใจทำให้พองจึงใช้ดิสก์หรือ memory จนเต็มได้

เจ้าของไฟล์, file capability และ `trusted.*` ตั้งได้เฉพาะ root ฟังก์ชันแตก layer จึงรับ `Privilege` แบบ `Unprivileged` ใช้เฉพาะใน test ส่วน CLI ใช้ `Root` เสมอ

Whiteout ([OCI layer spec](https://github.com/opencontainers/image-spec/blob/main/layer.md#whiteouts))

| ใน tar | บนดิสก์ |
|---|---|
| `.wh.<name>` | char device 0/0 ชื่อ `<name>` |
| `.wh..wh..opq` | xattr `trusted.overlay.opaque=y` ที่โฟลเดอร์แม่ |
| `.wh.` ที่ชื่อที่เหลือว่าง, `.` หรือ `..` | ล้มเหลว |
| `.wh..wh.` อื่น (ของ AUFS) | ข้าม |

whiteout มีผลเฉพาะ layer ล่าง ไม่ว่าอยู่ลำดับใดใน tar ดังนั้นถ้า layer เดียวกันมีทั้ง `.wh.a` และ `a`: ไฟล์ `a` ชนะ และถ้า `a` เป็นโฟลเดอร์ให้ตั้ง opaque ที่ `a`

## Flow: run

```mermaid
sequenceDiagram
  participant S as rocker run (supervisor)
  participant I as __init (PID 1)
  S->>S: อ่าน option, ตรวจ root และ host, pull ถ้าไม่มี image
  S->>S: สร้าง container + ถือ supervisor lock
  S->>S: สร้าง cgroup, socketpair และ pipe
  S->>I: clone3 เข้า cgroup พร้อม namespace ใหม่
  S->>I: InitSpec (JSON)
  I->>I: mount, pivot_root, เปิด TTY, เปลี่ยน user
  I->>S: ready (พร้อม PTY master ถ้ามี)
  S->>S: state = running
  S->>I: go
  I->>I: execve
  I-->>S: socket ปิด = สำเร็จ, หรือ error กลับมา
  S->>S: ส่งต่อ I/O และ signal (ถ้า error ให้ state = created)
  I-->>S: จบการทำงาน (pidfd)
  S->>S: เก็บกวาด, state = exited หรือลบถ้า --rm
```

### ขั้นของ supervisor

1. **ตรวจก่อนสร้าง**: option, euid, cgroup v2, namespace, overlayfs, ชนิด filesystem ของ store และ kernel 6.8 ขึ้นไป ล้มเหลวตรงนี้ไม่ทิ้งอะไรไว้
2. **Signal**: เริ่มรับผ่าน `signalfd` ก่อนสร้าง container signal ที่มาระหว่างเตรียมจึงไม่ฆ่า supervisor แล้วทิ้งของค้าง
3. **ชื่อ**: จองภายใต้ store lock ถ้าซ้ำให้ล้มเหลว ไม่ระบุให้สุ่ม
4. **cgroup**: สร้าง `/sys/fs/cgroup/rocker/<id>` ใช้ติดตามและฆ่าทั้งกลุ่ม M1 ไม่ตั้ง limit
5. **`clone3`** จาก main thread: `NEWPID | NEWNS | NEWUTS | NEWIPC | NEWNET | INTO_CGROUP | PIDFD` ลูกเรียกเฉพาะ function ที่ปลอดภัยหลัง fork แล้ว exec ตัวเองเป็น `__init` ทันที ผ่าน fd ของ mount แบบอ่านอย่างเดียว เพราะ container เข้าถึงไฟล์โปรแกรมที่สร้างมันผ่าน `/proc/<pid>/exe` ได้ และจะเขียนทับ `rocker` บน host ได้ถ้าไม่กัน
6. **สถานะ**: เขียน `running` ก่อนส่ง `go` ไม่ใช่หลัง `execve` สำเร็จ เพื่อไม่ให้ container ที่รันไปแล้วค้างเป็น `created` เมื่อ supervisor ตายในช่วงนั้น ถ้า `execve` ล้มเหลวให้เขียนกลับเป็น `created`
7. **เก็บกวาด** (ทุกเส้นทางหลังขั้น 4 รวมกรณี start ไม่สำเร็จ): `cgroup.kill`, ลบ cgroup โดยลองซ้ำจน process หมด (ไม่เกิน 10 วินาที), เขียน state หรือลบ container โฟลเดอร์ `/sys/fs/cgroup/rocker` คงไว้

mount ทั้งหมดอยู่ใน namespace ของ container kernel จึงลบให้เมื่อ process สุดท้ายจบ

### ขั้นของ init

1. ตั้ง `CLOEXEC` ให้ทุก fd ตั้งแต่ 3 ขึ้นไป, `umask 022`, `setsid`
2. `mount("/", MS_REC | MS_PRIVATE)` เพื่อไม่ให้ mount หลุดไป host
3. `unshare(CLONE_NEWCGROUP)` ต้องทำที่นี่ ไม่ใส่ใน `clone3` เพราะ kernel ใช้ cgroup ของผู้เรียกเป็นราก ซึ่งขณะนั้นยังเป็นของ supervisor
4. ตั้ง hostname เป็น 12 ตัวแรกของ ID
5. mount overlay ที่ `rootfs/` แบบ `nodev` ถ้า image มี diffID ซ้ำ ให้ใช้เฉพาะชั้นบนสุด เพราะ kernel ไม่รับ lowerdir ซ้ำ (`ELOOP` ทดลองแล้ว) และชั้นล่างที่ซ้ำไม่มีผลต่อเนื้อหา
6. mount ตามตารางนี้ รายการคงที่อยู่ใน `runtime::rootfs` ปลายทางเปิดด้วย `openat2(RESOLVE_IN_ROOT)` แล้ว `move_mount` ลง fd นั้น image ที่ทำ `/proc` เป็น symlink จึงพาไป mount บน host ไม่ได้

   | ปลายทาง | ชนิด |
   |---|---|
   | `/proc` | `proc` |
   | `/dev` | `tmpfs` พร้อม `null zero full random urandom tty` และ symlink `fd stdin stdout stderr ptmx` |
   | `/dev/pts` | `devpts` แบบ `newinstance` |
   | `/dev/shm`, `/dev/mqueue` | `tmpfs` 64 MiB, `mqueue` |
   | `/sys`, `/sys/fs/cgroup` | `sysfs`, `cgroup2` แบบอ่านอย่างเดียว |

7. ปิดและตั้ง `/proc`, `/sys` เป็นอ่านอย่างเดียวตาม[การลดสิทธิ์](#การลดสิทธิ์) แล้ว `chdir(rootfs)`, `pivot_root(".", ".")`, `umount2(".", MNT_DETACH)`, `chdir("/")`
8. ถ้าใช้ `-t`: เปิด PTY จาก devpts ของ container, `TIOCSCTTY`, ต่อเข้า stdio, bind เป็น `/dev/console`
9. หา user จาก `/etc/passwd` และ `/etc/group` ใน container; สร้าง working dir ถ้าไม่มี แล้ว `chdir` และตรวจว่ายังอยู่ใต้ราก
10. ลด bounding set, `setgroups`, `setgid`, `setuid` แล้วตั้ง capability ที่เหลือ
11. ตั้ง `PDEATHSIG=SIGKILL` **หลัง**ขั้น 10 เพราะการเปลี่ยน credential ล้างค่านี้ แล้วส่ง `ready` และรอ `go` ถ้า socket ปิดแสดงว่า supervisor ตายไปแล้ว ให้จบ
12. คืน signal ทั้งหมดเป็นค่าเริ่มต้น หา executable จาก `PATH` ของ container (เฉพาะรายการแบบ absolute) แล้ว `execve`

M1 ไม่เปิด network: namespace ใหม่มีเพียง `lo` ที่ยังปิด และไม่เขียน `/etc/hosts` หรือ `/etc/resolv.conf` ส่วนนี้เพิ่มแล้วใน [M2a](rocker-m2a.md#network)

### การลดสิทธิ์

รองรับ REQ-018 ใช้สามชั้นร่วมกัน เพราะแต่ละชั้นปิดคนละทาง

1. **Capability**: ชุดเริ่มต้นของ Docker **ยกเว้น `MKNOD`** เหลือ `AUDIT_WRITE CHOWN DAC_OVERRIDE FOWNER FSETID KILL NET_BIND_SERVICE NET_RAW SETFCAP SETGID SETPCAP SETUID SYS_CHROOT` ตั้งทั้ง bounding, permitted และ effective ส่วน inheritable และ ambient ว่าง
2. **`nodev`** บน rootfs และทุก mount ยกเว้น `/dev` ที่ rocker สร้าง device เอง เพราะ image อาจมี block device ของดิสก์ติดมาใน layer อยู่แล้ว การตัด `MKNOD` อย่างเดียวจึงไม่พอ
3. **`/proc` และ `/sys`**: root ใน container ยังเป็น UID 0 ของ host จึงเขียนไฟล์ที่ตรวจเฉพาะเจ้าของได้โดยไม่ต้องมี capability
   - อ่านอย่างเดียว: `/proc/bus`, `/proc/fs`, `/proc/irq`, `/proc/sys`, `/proc/sysrq-trigger` และ `/sys` ทั้งหมด
   - ปิดไม่ให้เห็น: `/proc/acpi`, `/proc/asound`, `/proc/kcore`, `/proc/keys`, `/proc/latency_stats`, `/proc/sched_debug`, `/proc/scsi`, `/proc/timer_list`, `/proc/timer_stats`, `/sys/firmware`
   - container ยกเลิก mount เหล่านี้ไม่ได้เพราะไม่มี `SYS_ADMIN`

เลือกตัด `MKNOD` แทนการคงไว้แล้วจำกัดด้วย eBPF แบบ Docker เพราะไม่ต้องเขียนและ load โปรแกรม eBPF ผลที่ต่างจาก Docker: `mknod` ของ device ใน container และใน `RUN` ใช้ไม่ได้ (FIFO ยังใช้ได้) AC-018-6 อนุญาตให้มีน้อยกว่าได้

ไม่ตั้ง `no_new_privs` เพื่อให้ `su` และไฟล์ setuid ทำงาน ยังไม่มี seccomp และ user namespace จึงยังไม่ใช่ขอบเขตความปลอดภัยสำหรับ image ที่ไม่น่าเชื่อถือ

### การรวมค่า

- argv = `ENTRYPOINT` + (อาร์กิวเมนต์ท้าย หรือ `CMD`) ถ้าใช้ `--entrypoint` ให้ทิ้งทั้ง `ENTRYPOINT` และ `CMD` ของ image ถ้าได้ argv ว่างให้ออก 125
- env = ค่าเริ่มต้น (`PATH`, `HOSTNAME`, `HOME`, `TERM=xterm` เมื่อมี TTY) แล้วทับด้วยของ image แล้ว `-e` ส่วน `-e NAME` ที่ไม่มีค่าให้ใช้ค่าจาก host
- `-u` รับ `user`, `uid`, `user:group`, `uid:gid`

## I/O, TTY, signal และ exit code

**ไม่ใช้ `-t`**: ต่อ stdout และ stderr ด้วย pipe แยกกัน มี thread คัดลอกตัวละ stream ไม่ส่ง fd ของ terminal ให้ container ตรง เพื่อให้โปรแกรมเห็นว่าไม่ใช่ TTY เหมือน Docker และ M3 ดัก log ได้ ตั้งเจ้าของ pipe เป็น user ของ container เพื่อให้เปิด `/dev/stdout` ได้ ไม่ใช้ `-i` ให้ stdin เป็น `/dev/null` ของ container ไม่ใช่ของ host เพราะ `chmod /dev/stdin` จะไปแก้ของ host ถ้าผู้อ่าน output ปิดไป (เช่น `| head`) ให้ปิด pipe เพื่อให้ container รู้ หลัง PID 1 จบ ต้องอ่าน output จน EOF ก่อนออก

**ใช้ `-t`**: supervisor รับ PTY master ผ่าน `SCM_RIGHTS`, ตั้งขนาดก่อน `go`, ปรับตาม `SIGWINCH` ถ้าเขียน output ไม่ได้ให้ถือเหมือนปิด terminal ถ้าใช้ `-i` ร่วมด้วยต้องมี terminal ไม่เช่นนั้นออก 125 เปลี่ยน terminal ของ host เป็น raw mode ผ่าน guard ที่คืนค่าใน `Drop` และออกจากโปรแกรมด้วยการ return จาก `main` เท่านั้น เพราะ `process::exit` ไม่เรียก `Drop`

**Signal**: ส่งต่อ `HUP INT QUIT TERM USR1 USR2` ถึง PID 1 ด้วย pidfd container อยู่คนละ session จึงไม่ได้รับ Ctrl-C ซ้ำสองทาง PID 1 ที่ไม่ได้ตั้ง handler จะไม่ตอบสนองต่อ `TERM` และ `INT` ซึ่งเป็นพฤติกรรมของ kernel เช่น `run alpine sleep 100` กด Ctrl-C แล้วไม่หยุด จึงนับ `INT` และ `TERM` รวมกัน ครั้งที่ 1 และ 2 ส่งต่ออย่างเดียว ครั้งที่ 3 เขียน `cgroup.kill` และจบด้วย 137 (AC-002-12) เมื่อใช้ `-t` Ctrl-C เป็น byte ที่เข้า PTY จึงไม่นับเอง

**ปิด terminal** (AC-002-13): เมื่อได้ `SIGHUP` ให้ส่งต่อแล้วจับเวลา 10 วินาที ถ้ายังไม่จบให้ `cgroup.kill` เผื่อเก็บกวาดไว้ 2 วินาที `poll` ของ terminal ที่ได้ `POLLHUP` ให้ถือเหมือนได้ `SIGHUP` ใช้ได้แม้ไม่มี `-i` เพราะ `sudo` ที่คั่นอยู่อาจไม่ส่ง signal ต่อ ถ้า `SIGHUP` ถูกตั้งให้ข้ามมาก่อน (`nohup`) ให้คงตามนั้น output ที่เขียนไม่ได้ต้องไม่ทำให้ supervisor จบก่อนเก็บกวาด

**Exit code**

| กรณี | ค่า |
|---|---|
| คำสั่งจบปกติ | ค่าเดิม |
| ถูก signal `n` | `128 + n` |
| option ผิด, ไม่ใช่ root, host ไม่พร้อม, pull ไม่ได้, user ไม่มี | 125 |
| `EACCES`, เป็นโฟลเดอร์, `ENOEXEC` | 126 |
| ไม่พบคำสั่ง | 127 |
| supervisor ตายก่อนบันทึก | 255 ใน `ps -a` |

คำสั่งอื่นนอกจาก `run`: ใช้ผิดรูปแบบ 125, ล้มเหลว 1

start ไม่สำเร็จและไม่มี `--rm` ให้คง container ไว้ในสถานะ `created` ตาม Docker

## คำสั่งดูและลบ

- `ps` แสดงเฉพาะ `running`; `ps -a` แสดงทั้งหมด เช่น `Exited (3) 2 minutes ago`
- `images` แสดงขนาดเป็นผลรวมของไฟล์หลังแตก image ไม่มีชื่อแสดง `<none>`
- `rm`: ถ้า supervisor lock ถูกถืออยู่ให้ล้มเหลว; `rm -f` เขียน `cgroup.kill` แล้ววนรอให้ supervisor เก็บกวาด ไม่เกิน 10 วินาที ถ้าใช้ `--rm` และหายไปแล้วถือว่าสำเร็จ
- `rmi`: มี container ใช้ image อยู่ให้ล้มเหลวเสมอตาม AC-003-5 แม้ยังมี tag อื่น; ลบด้วยชื่อคือเอาชื่อออก และลบ image เมื่อเป็นชื่อสุดท้าย; ลบด้วย ID ที่มีหลายชื่อให้ล้มเหลว
- หลังลบ image ให้ลบ layer ที่ไม่มี image หรือ container ใดอ้าง โดยคิดจากข้อมูลจริงทุกครั้ง ไม่เก็บตัวนับ

## การกู้สถานะ

คำสั่งที่ถือ store lock ทำก่อนงานของตัวเอง:

1. ลบ `tmp/*` ที่ล็อกได้ (เจ้าของตายแล้ว)
2. container ที่ supervisor lock ว่างแต่สถานะเป็น `running`: `cgroup.kill` และลบ cgroup ถ้ายังมี แล้วตั้ง `exited` 255 หรือลบถ้าเป็น `--rm`
3. container สถานะ `created` ที่ lock ว่าง: ลบ cgroup ที่ค้าง คงสถานะเดิม

| เหตุการณ์ | ผล |
|---|---|
| PID 1 ถูก `kill -9` | supervisor เห็นและบันทึก 137 |
| supervisor ถูก `kill -9` | `PDEATHSIG` ฆ่า PID 1; ถ้าค่านี้ถูกล้าง (เช่น exec ไฟล์ setuid) คำสั่งถัดไปฆ่าผ่าน cgroup |
| host หรือ WSL2 restart | ล็อก, cgroup และ mount หายเอง คำสั่งถัดไปแก้สถานะ |

แตะเฉพาะ cgroup ของ ID ที่อยู่ใน store ของตัวเอง

## Error

- แต่ละ module มี enum ของตัวเองด้วย `thiserror` และรวมที่ `rocker::Error` ข้อความผู้ใช้ขึ้นต้น `rocker: ` ออกทาง stderr
- ข้อความมีสิ่งที่ทำ ค่าที่ผู้ใช้ป้อน และสาเหตุ เช่น `rocker: pull docker.io/library/alpine:x: manifest not found`
- error จาก init ส่งกลับเป็น JSON มีขั้นตอน, `errno` และ path supervisor แปลงเป็น 125/126/127 จากชนิด error ไม่เทียบข้อความ
- `ENOSPC` บอกว่าดิสก์เต็มพร้อม path; เก็บกวาดไม่สำเร็จให้เตือน แต่ไม่ทับ exit code ของ container

## สภาพแวดล้อมพัฒนา

repo อยู่บน `/mnt/d` ซึ่งเป็น 9p: ช้า และ permission ไม่ตรงกับ Linux

| สิ่ง | ที่วาง |
|---|---|
| source | `/mnt/d/...` ตามเดิม |
| target dir | `CARGO_TARGET_DIR=$HOME/.cache/rocker-target` แยกต่อ distro อยู่แล้ว และไม่ปนกับ cargo ของ Windows |
| ข้อมูล rocker | `/var/lib/rocker` บน ext4; preflight ปฏิเสธ 9p |
| ข้อมูลของ test | โฟลเดอร์ชั่วคราวบน ext4 ผ่าน `ROCKER_ROOT` |

Git ตั้ง `core.autocrlf=true` จึงต้องมี `.gitattributes` กำหนด `eol=lf` ให้ script และ fixture และ fixture ที่ต้องใช้ mode หรือ symlink ให้สร้างตอนรัน test

## แนวทางทดสอบ

| ระดับ | สิทธิ์ | ครอบคลุม |
|---|---|---|
| 1. unit/integration | ผู้ใช้ปกติ | ชื่อ image, รวมค่า, store และล็อก, exit code, registry จำลองบน loopback (404, 401, 429, digest ผิด, ตัดกลางทาง, ไม่มี amd64), path ของ layer |
| 2. user namespace | ผู้ใช้ปกติผ่าน `unshare -Ur...` | overlay, whiteout, mount, `pivot_root` ใช้ `userxattr` แทน `trusted.*` เฉพาะใน test |
| 3. root | root | cgroup, owner จริง, `trusted.*`, device และ AC แบบ end-to-end |

ระดับ 2 รันทุกคำสั่งผ่าน binary `rocker-userns` ซึ่งไม่ใช้ cgroup และใช้ `userxattr` สถานการณ์ใน `tests/common/scenarios.rs` ใช้ร่วมกับระดับ 3 ไม่ได้แปลว่า rocker รองรับ rootless ระดับ 3 ใช้ `#[ignore = "requires root"]` เพื่อให้ `cargo test` ปกติผ่านโดยไม่ต้องใช้ root และไม่ข้ามแบบเงียบๆ

ระดับ 3 ผู้ใช้รันเองใน terminal: build ด้วยผู้ใช้ปกติ แล้วใช้ `sudo` เรียกเฉพาะ test binary agent รันเองไม่ได้ ผลจึงถือว่ายังไม่พิสูจน์จนกว่าผู้ใช้จะรัน test ที่ต่อ registry จริงใช้ `#[ignore = "needs the internet"]` และไม่ต้องใช้ root

```bash
export CARGO_TARGET_DIR=$HOME/.cache/rocker-target
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=sudo cargo test --test m1_root -- --ignored
```

## ตาราง AC

"ระดับ" คือระดับทดสอบต่ำสุดที่ยืนยัน AC ได้จริง

| AC | รองรับด้วย | ระดับ |
|---|---|---|
| 001-1, 001-2 | `reference`, flow pull | 3 (คำสั่ง `pull` ผ่านแล้วด้วย root; 001-1 ยังรอ `images`) |
| 001-3 | challenge ทั่วไป, media type ของ OCI และ Docker | 3 (ผ่านกับ registry จริงโดยไม่ใช้ root; ยังไม่ได้รันด้วย root กับ registry อื่นนอกจาก Docker Hub) |
| 001-4 | `refs.json` แก้เป็นขั้นสุดท้าย, error มีชื่อเต็ม | 1 |
| 001-5 | ตรวจ digest ก่อนแตก และ diffID หลังแตก | 1 |
| 001-6 | `tmp/` ที่มีล็อก, `rename` | 1 |
| 001-7 | เลือก platform | 1 |
| 001-8 | แปลง 429 เป็น error เฉพาะ | 1 |
| 002-1 | flow run | 3 |
| 002-2 | `engine::run` เรียก pull | 3 |
| 002-3 | PID namespace, `/proc` ใหม่, `execve` ทับ init | 3 |
| 002-4 | `upper/` ต่อ container | 3 |
| 002-5 | UTS namespace | 3 |
| 002-6 | pidfd, ตาราง exit code | 3 |
| 002-7 | ตาราง exit code, error จาก init | 3 |
| 002-8 | การรวมค่า | 1 |
| 002-9 | การรวมค่า, หา user | 3 |
| 002-10 | PTY, raw mode guard | 3 และตรวจด้วยมือ |
| 002-11 | เก็บกวาดทุกเส้นทาง | 3 |
| 002-12 | นับ signal, `cgroup.kill` | 3 |
| 002-13 | จับเวลาหลัง `SIGHUP`, `EIO` ของ terminal | 3 และตรวจด้วยมือ |
| 003-1 | `images/*/meta.json` และ config | 1 |
| 003-2 | `state.json`, การกู้สถานะ | 3 |
| 003-3, 003-4 | supervisor lock, `cgroup.kill` | 3 |
| 003-5 | ตรวจ container ภายใต้ store lock | 1 |
| 003-6 | layer แชร์ตาม diffID, หา layer ที่ไม่มีใครอ้าง | 3 |
| 003-7 | store ว่าง | 1 |
| 004-1 | ตรวจ euid ก่อนเปิด store | 1 |
| 004-2 | `--help`, `--version` ไม่แตะ store | 1 |
| 004-3 | `preflight` รับ path ของ host เป็นพารามิเตอร์ | 1 |
| 004-4 | error มีค่าที่ป้อน | 1 |
| 004-5 | `preflight` อ่านรุ่น kernel จากพารามิเตอร์ | 1 |
| 005-1 | mount ใน namespace, ลบ cgroup | 3 |
| 005-2 | supervisor บันทึก 137 | 3 |
| 005-3 | `flock`, การกู้สถานะ | 1 จำลอง และตรวจ restart จริงด้วยมือ |
| 005-4 | store lock, ID สุ่ม | 3 |
| 018-1 | ไม่มี `SYS_ADMIN` | 3 |
| 018-2 | ไม่มี `SYS_TIME`, `/proc/sys` อ่านอย่างเดียว | 3 |
| 018-3 | capability ที่คงไว้ | 3 ตรวจเมื่อจบ M2a |
| 018-4 | ไม่มี `MKNOD`, `nodev` | 3 รวม image ที่มี block device ใน layer |
| 018-5 | คง `CHOWN SETUID SETGID`, ไม่ตั้ง `no_new_privs` | 3 |
| 018-6 | ลด bounding set | 3 |

กรณีพิเศษที่เกี่ยวกับ M1: ส่วนต้นของ ID ที่กำกวม, ชื่อซ้ำ, ดิสก์เต็ม และ path ออกนอก image ครอบคลุมในหัวข้อข้างต้น

## ตรวจว่าไม่ปิดทาง M2-M4

ไม่มีรายการใดสร้างใน M1

| ความต้องการ | ทำไมทำได้ |
|---|---|
| layer จาก `RUN`/`COPY` | `upper/` มี whiteout รูปแบบเดียวกับ `layers/*/diff` อยู่แล้ว เพิ่มเพียงการสร้าง tar เพื่อหา diffID และตัด xattr ภายในของ overlay |
| build cache | อ้าง layer ด้วย diffID เพิ่มโฟลเดอร์ดัชนีได้โดยไม่แตะของเดิม |
| `FROM scratch` | image คือรายการ diffID ซึ่งว่างได้ใน data model แต่ overlayfs ไม่รับ mount ที่ไม่มี layer ล่าง M2 ต้องเพิ่มโฟลเดอร์ว่างหนึ่งชั้น; M1 ปฏิเสธ image ที่ไม่มี layer |
| stage ชั่วคราวไม่มี tag | `images/` ไม่ขึ้นกับ `refs.json`; M2 ต้องเพิ่ม build ที่กำลังทำเป็นผู้อ้าง เพื่อไม่ให้ `rmi` ลบ layer |
| `COPY --from=<image>` | mount layer ของ image นั้นใน namespace ชั่วคราว; แบบอ่านอย่างเดียวต้องมีอย่างน้อยสองชั้น ถ้ามีชั้นเดียวอ่านจาก `diff/` ตรง |
| `RUN --mount`, `VOLUME`, `-v` | เพิ่มรายการ mount ต่อการรันใน `InitSpec` ทำหลัง overlay และก่อน `pivot_root` ขณะยังเห็น path ของ host จึงเพิ่มชนิด bind ได้ เนื้อหาอยู่คนละ mount ไม่ลง `upper/` |
| จุด mount เปล่าใน layer | โฟลเดอร์ปลายทางที่สร้างใหม่ **ติดอยู่ใน `upper/`** รวม `/proc`, `/dev`, `/sys` M2 ต้องลบออกก่อน commit |
| cache mount, volume | เพิ่มโฟลเดอร์ระดับเดียวกับ `layers/` |
| `HEALTHCHECK`, `ONBUILD`, `SHELL`, `STOPSIGNAL` | เก็บ config เป็น bytes เดิม; ผู้รันตรวจตามรอบอยู่ใน ADR-0001 |
| `RUN` ใน build | ใช้ supervisor และ init ชุดเดียวกัน; `RUN` ที่สร้าง device node จะล้มเหลว ต่างจาก Docker |
| network | supervisor ตั้งค่า network namespace ได้ระหว่าง `clone3` กับการส่ง `InitSpec`; ทุก distro ใน WSL2 ใช้ network namespace เดียวกัน M2/M4 ต้องกันชื่อ bridge, IP และ port ชนข้าม distro |
| limit | เปิด controller ที่ `rocker/cgroup.subtree_control` แล้วตั้งค่าก่อน `clone3` |

## ความเสี่ยง

| ความเสี่ยง | การรับมือ |
|---|---|
| root ใน container ยังเป็น UID 0 ของ host และไม่มี seccomp | ลดสิทธิ์สามชั้น และระบุในคู่มือให้รันเฉพาะ image ที่เชื่อถือ |
| systemd ถือว่าตนดูแล cgroup ทั้งต้นไม้ แต่ rocker สร้าง `rocker/` เองที่ราก | ใช้ไปก่อน ทดสอบว่า `daemon-reload` ไม่กระทบ ถ้ามีปัญหาย้ายไปใต้ scope ที่ delegate |
| แตก layer ผิดแล้วเขียนทับไฟล์ host | ทดสอบ tar อันตรายในระดับ 1-2 ให้ครบก่อนรันด้วย root ครั้งแรก |
| ความต่างระหว่างระดับ 2 กับ root จริง | AC ถือว่าผ่านเมื่อผ่านระดับ 3 เท่านั้น |

## ลำดับลงมือทำ

| ขั้น | งาน | ตรวจด้วย |
|---|---|---|
| 1 | project, CLI โครงเปล่า, ตรวจ root, `.gitattributes` | `--help` exit 0, ไม่ใช่ root ได้ error, `fmt`/`clippy`/`test` ผ่าน |
| 2 | `reference`, store, ล็อก, เขียนไฟล์แบบ atomic | unit test รวมหลาย process แย่งล็อก |
| 3 | `unpack` | tar อันตราย, whiteout, hard link ในระดับ 1-2 |
| 4 | `registry` และ `pull` | registry จำลอง: AC-001-4 ถึง 001-8 |
| 5 | `images`, `rmi`, ลบ layer | AC-003-1, 003-5, 003-7; pull จริงครั้งแรกด้วย root |
| 6 | `init`: overlay, mount, `pivot_root`, การลดสิทธิ์ | test ระดับ 2 |
| 7 | preflight ของ kernel, `clone3`, cgroup, supervisor แบบไม่มี TTY, `run --rm` | AC-002-1, 002-3 ถึง 002-7, 004-5, 005-1, 018-1, 018-2, 018-4 ถึง 018-6 |
| 8 | option ที่เหลือ, หา user | AC-002-2, 002-8, 002-9 |
| 9 | `ps`, `rm`, การกู้สถานะ | AC-002-11, 003-2 ถึง 003-4, 003-6, 005-2 ถึง 005-4 |
| 10 | TTY, resize, signal, ปิด terminal | AC-002-10, 002-12, 002-13 |
| 11 | preflight ครบ, ข้อความ error, `readme.md` | AC-004-1 ถึง 004-4 แล้วรัน AC ทั้งหมดซ้ำ (ยกเว้น 018-3) |

## สิ่งที่พิสูจน์แล้วและยังไม่พิสูจน์

ทดลองเมื่อ 2026-12-30 บน Ubuntu-24.04 ใน user namespace บน tmpfs ไม่ใช้ root:

- `lowerdir+` 200 ชั้น โดย path ยาวกว่า 64 ตัวอักษรต่อชั้น, whiteout, `redirect_dir=nofollow`, `pivot_root(".", ".")`
- mount `/proc` ผ่าน fd จาก `RESOLVE_IN_ROOT` เมื่อ `/proc` ใน image เป็น symlink แบบ absolute
- `PDEATHSIG` จาก parent นอก namespace ฆ่า PID 1 ได้ และ PID 1 ที่ไม่มี handler ไม่ตอบสนอง `SIGTERM`
- Docker Hub: token, 404, 401 และ redirect ของ blob; registry อื่น (`quay.io`, `mcr.microsoft.com`) ตอบ manifest โดยไม่ต้องใช้ token

จากโค้ดขั้นที่ 1-4 บน kali-linux และ Ubuntu-24.04 โดยไม่ใช้ root:

- build ด้วย crate ใน ADR-0003 ได้ทั้งสอง distro
- แตก layer อันตราย, whiteout ผ่าน overlayfs จริง, pull จาก registry จำลองและจาก registry จริง 5 เจ้า

ผู้ใช้รันด้วย root เมื่อ 2026-12-30 ผ่าน 4/4 ทั้งบน kali-linux และ Ubuntu-24.04 (`tests/m1_root.rs` ที่ commit `9ebecc8`):

- เจ้าของไฟล์, device, file capability, `trusted.overlay.opaque` กับ overlay ปกติ และคำสั่ง `rocker pull` ทั้งกับ registry จำลองและ Docker Hub

จากโค้ดขั้นที่ 5-11 บน kali-linux และ Ubuntu-24.04 โดยไม่ใช้ root (ระดับ 1-2):

- ทุกคำสั่งของ M1 ผ่าน user namespace: overlay, `sysfs`, `cgroup2`, `mqueue`, การลดสิทธิ์, exit code, signal, TTY, ปิด terminal, การกู้สถานะ และรัน 5 container พร้อมกัน

ผู้ใช้รัน `tests/m1_root.rs` ด้วย root เมื่อ 2026-12-30 ผ่าน 40/40 ทั้งบน kali-linux และ Ubuntu-24.04:

- `CLONE_INTO_CGROUP`, `cgroup.kill`, `rm -f`, การสร้าง device, `nodev` กับ device จริง, `-u` ที่ไม่ใช่ root, `/proc/sys` อ่านอย่างเดียวเมื่อเป็น root จริง และการรัน Alpine

ผู้ใช้ตรวจด้วยมือเมื่อ 2026-12-30 ผ่านครบ:

- ใช้ shell โต้ตอบผ่าน `sudo` ใน terminal จริง, ปิดหน้าต่าง terminal และ `wsl --shutdown`

## การตัดสินใจของผู้ใช้

เมื่อ 2026-12-30 (ตามที่ผู้ประสานงานแจ้ง)

1. ผู้ใช้รัน test ที่ต้องใช้ root เองผ่าน `sudo`
2. ลดสิทธิ์ใน container ตั้งแต่ M1
3. Ctrl-C หรือ `SIGTERM` ครั้งที่ 3 บังคับหยุด container แบบ foreground
4. kernel ขั้นต่ำ 6.8
