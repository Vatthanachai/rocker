# rocker M2a: build Dockerfile แบบ stage เดียว

สถานะ: ร่าง
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: [requirement](../requirements/rocker-v1.md) REQ-006, 007, 008, 010, 011, 025 และ AC-018-3, [design M1](rocker-m1.md), [ADR-0004](../adr/0004-container-network.md)

ความคืบหน้า (2026-12-30): เขียนโค้ดครบทุกส่วน test ที่ไม่ใช้ root และ `tests/live_network.rs` ผ่านทั้งบน kali-linux และ Ubuntu-24.04 root test ของ `3ec701c` ใน CI ผ่าน `m1_root` 40/40, `m2a_root` 35/35 และ `network_root` 15/16 ข้อที่ล้มเหลวเกิดจากชื่อ container ใน test สั้นเกินไปและแก้แล้ว เหลือยืนยันข้อนั้นใน CI, รัน `live_network` ด้วย root และตรวจด้วยมือบน WSL แล้วจึงปิด M2a

## ภาพรวม

```mermaid
flowchart LR
  DF[Dockerfile] --> P[dockerfile: แยกและตรวจทั้งไฟล์]
  P -->|ไม่มีข้อผิดพลาด| B[engine::build]
  CTX[context + .dockerignore] --> C[context: เลือกไฟล์]
  C --> B
  B -->|RUN| S[supervisor + init เดิม]
  B -->|COPY, WORKDIR| F[init ทำงานไฟล์แทน execve]
  S --> U[upper/]
  F --> U
  U --> K[store::pack: คิด diffID]
  K --> I[image]
```

| Module | หน้าที่ |
|---|---|
| `dockerfile` | แยกบรรทัด คำสั่ง flag และตัวแปร ไม่แตะดิสก์ |
| `context` | `.dockerignore`, wildcard, symlink, รายชื่อไฟล์ที่จะคัดลอก |
| `engine::stage` | ตัวแปรและ config ของ image ไม่แตะดิสก์ |
| `engine::build` | หา base image รันแต่ละขั้น และบันทึก image |
| `engine::inspect` | ข้อมูลของ container และ image เป็น JSON |
| `runtime::files` | คัดลอกไฟล์และสร้างโฟลเดอร์ภายใน container |
| `runtime::network` | network ของ container ใน thread ของ supervisor |
| `store::build` | พื้นที่ชั่วคราวของ build และ layer ที่กำลังใช้ |
| `store::pack` | เปลี่ยน `upper/` เป็น tar เพื่อคิด diffID |

## Parser

1. ตัด BOM และรับ CRLF; อ่าน directive ที่หัวไฟล์; ต่อบรรทัดด้วย `\` โดยข้าม comment และบรรทัดว่างระหว่างกลาง
2. แยก flag (`--name[=value]`) แล้วแยกอาร์กิวเมนต์ตามชนิดคำสั่ง
3. ตรวจไวยากรณ์ของ `$...` ทุกจุดที่จะแทนค่า
4. เก็บข้อผิดพลาดทุกจุดพร้อมเลขบรรทัด แล้วรายงานรวมครั้งเดียวก่อนอ่าน context, pull หรือรันขั้นใด (AC-010-1, AC-010-2)

ข้อผิดพลาดแยกสามแบบ: ไม่รู้จักคำสั่ง, รู้จักแต่ยังไม่รองรับ และใช้ผิดรูปแบบ เนื้อหาของ heredoc ถูกข้ามเพื่อไม่ให้รายงานเป็นคำสั่งที่ไม่รู้จัก

ยังไม่รองรับใน M2a: `FROM` ครั้งที่สอง, `FROM scratch`, `FROM --platform`, `COPY --from` (M2b); `ADD`, `ONBUILD`, heredoc (M2c); `RUN --mount` (M2d) base image ที่มี `OnBuild` ให้ล้มเหลวหลัง pull เพราะรู้ได้เมื่ออ่าน config แล้ว ส่วน `FROM x AS y` ที่มี stage เดียวใช้ได้ เพราะไม่เปลี่ยนผล

## ตัวแปร

| ที่ใช้ | ค่า |
|---|---|
| `FROM` | `ARG` ก่อน `FROM` และ platform (`TARGETARCH` ฯลฯ) |
| ใน stage | ตัวที่มาทีหลังระหว่าง `ENV` (รวมของ base) กับ `ARG` |
| environment ของ `RUN` | เหมือนข้างบน และเพิ่ม `HTTP_PROXY` ฯลฯ ที่ส่งมาด้วย `--build-arg` |
| config ของ image | `ENV` เท่านั้น |

- ค่า `ARG`: `--build-arg` แล้วค่าเริ่มต้นในบรรทัดนั้น แล้ว `ARG` ชื่อเดียวกันก่อน `FROM` หรือ platform
- ตัวแปรในคำสั่งหนึ่งเห็นค่าก่อนคำสั่งนั้นเสมอ
- แทนค่าใน `FROM ARG ENV LABEL COPY WORKDIR USER EXPOSE VOLUME STOPSIGNAL` และค่าของ flag ส่วน `RUN CMD ENTRYPOINT` ให้ shell ใน container แทนเอง
- รองรับ `$v ${v} ${v:-w} ${v-w} ${v:+w} ${v+w}` แบบอื่นให้ล้มเหลวตาม REQ-010

## Build context

- context คือโฟลเดอร์ในเครื่อง `-f` เทียบกับโฟลเดอร์ปัจจุบัน อ่าน `<Dockerfile>.dockerignore` ก่อน `.dockerignore` เหมือน Docker
- pattern ตามกติกาของ Docker: ตรงกับ path หรือโฟลเดอร์แม่, บรรทัดสุดท้ายที่ตรงชนะ, `!` ยกเว้น, `**` ข้ามระดับ
- ต้นทางของ `COPY` ตีความเทียบรากของ context: `../x` จึงเท่ากับ `x` เหมือน BuildKit
- symlink ที่ระบุเป็นต้นทางถูกตามเหมือนรากของ context เป็น `/` ปลายทางของ symlink ต้องไม่ถูก ignore; symlink ภายในโฟลเดอร์ถูกคัดลอกเป็น symlink
- socket ถูกข้าม ส่วน device และ FIFO ให้ล้มเหลว

การป้องกันสองชั้น: ฝั่ง supervisor เลือกรายชื่อ path และฝั่งที่คัดลอกเปิดทุกไฟล์จาก fd ของ context ด้วย `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` ไฟล์ที่ถูกสลับเป็น symlink ระหว่าง build จึงทำให้ล้มเหลว ไม่ใช่รั่ว

## การรันแต่ละขั้น

ทุกขั้นที่แก้ไฟล์ใช้ overlay ใหม่: layer ทั้งหมดก่อนหน้าเป็น lower และ `upper/` ว่าง

- **`RUN`**: ใช้ supervisor และ init ของ M1 ตามเดิม รวมการลดสิทธิ์ (AC-018-3) ไม่มี stdin
- **`COPY`, `WORKDIR`**: init ทำงานใน namespace เดียวกันแต่ไม่ `execve` เปิด fd ของ context ก่อน `pivot_root` แล้วเขียนไฟล์หลัง `pivot_root` และหลังลดสิทธิ์ symlink ของ image จึงพาไปเขียนบน host ไม่ได้ ไม่ mount `/proc`, `/dev` และ `/sys` เพราะ `COPY` ต้องเขียนลง image
- **คำสั่งอื่น**: แก้ config อย่างเดียว

กติกาของ `COPY`: ต้นทางที่เป็นโฟลเดอร์คัดลอกเนื้อหา, ปลายทางที่ลงท้าย `/` หรือเป็นโฟลเดอร์อยู่แล้วรับไฟล์ไว้ข้างใน, โฟลเดอร์เดิมคง mode และเจ้าของ, ไฟล์เดิมถูกแทน, pattern ที่ตรงหลายไฟล์ต้องมีปลายทางลงท้าย `/`, ต้นทางที่เป็น pattern และไม่ตรงไฟล์ใดถูกข้ามพร้อมคำเตือน, เจ้าของคือ 0:0 หรือ `--chown` (ตัวเลขที่ไม่มี group ใช้เป็นทั้ง UID และ GID), ชื่อหาจาก `/etc/passwd` และ `/etc/group` ของ image `WORKDIR` สร้างโฟลเดอร์ให้ `USER` ปัจจุบันเหมือน BuildKit และค่าว่างคงโฟลเดอร์เดิมไว้พร้อมคำเตือน

- **symlink ใน image**: path ที่ระบุเป็นปลายทางถูกตามทุกส่วนรวมส่วนสุดท้าย แม้ปลายทางของ link ยังไม่มี ตัว link จึงคงอยู่ `..` หยุดที่รากของ image และเกิน 40 ชั้นให้ล้มเหลว ส่วนไฟล์ที่ลงใต้ปลายทางนั้นแทน link ที่ชื่อซ้ำ
- **โฟลเดอร์ที่สร้างให้** รวมโฟลเดอร์แม่ ได้เจ้าของจาก `--chown` และ mode จาก `--chmod` ที่เป็นตัวเลข (เฉพาะ 0777) ถ้าเป็นแบบ `u+x` ได้ 755 ตาม BuildKit

ต่างจาก Docker โดยตั้งใจ: หลายต้นทางหรือ pattern ที่ตรงหลายไฟล์โดยปลายทางไม่ลงท้าย `/` ใน Docker 29 ไฟล์ทับกันจนเหลือไฟล์เดียว rocker ให้ล้มเหลวตาม AC-007-10

## Network

รองรับ REQ-011 ตามทางเลือก ค. ใน [ADR-0004](../adr/0004-container-network.md) ใช้ทั้ง `run` และ `RUN` ไม่แก้ค่าใดของ host

```mermaid
flowchart LR
  A[โปรแกรมใน container] --> E[eth0 เป็น TUN]
  E -->|fd ส่งผ่าน socket ของ init| T[thread network ใน supervisor]
  T -->|TCP, UDP| S[socket ธรรมดาบน host]
  T -->|port 53 ของ 10.0.2.3-5| D[resolver ของ host]
```

| ไฟล์ใน `src/runtime/network/` | หน้าที่ |
|---|---|
| `interface.rs` | init สร้าง TUN และเปิด `lo` ด้วย `rtnetlink` |
| `stack.rs` | รับ packet และดูแลทุก connection ใน loop เดียว |
| `tcp.rs`, `udp.rs` | connection หนึ่งตัวและคู่รับส่ง UDP หนึ่งคู่ |
| `target.rs` | ตัดสินว่าปลายทางใดไปได้ |
| `wire.rs` | แยกและสร้าง packet |

ค่าใน container: `eth0` 10.0.2.100/24, gateway 10.0.2.2, MTU 65535, คิว 10000 packet

**TCP**
- container ได้คำตอบหลังปลายทางจริงรับแล้วเท่านั้น ปลายทางที่ปฏิเสธได้ RST, ไปไม่ถึงได้ ICMP และหมดเวลาไม่ได้คำตอบ
- การปิดข้างเดียวและ reset ถูกส่งต่อทั้งสองทิศทาง
- buffer 128 KiB ต่อทิศทาง ฝั่งที่ไม่อ่านทำให้อีกฝั่งหยุดรอ
- ข้อมูลที่ container ส่งแล้วถูกส่งต่อให้ไม่เกิน 1 วินาทีหลัง container จบ

**ขีดจำกัดต่อ container**: 512 TCP connection (เกินแล้ว container ลองใหม่เอง) และ 256 คู่ UDP (ทิ้งคู่ที่ไม่ใช้นานสุด หรือไม่ใช้เกิน 60 วินาที)

**DNS**: `/etc/resolv.conf` ชี้ 10.0.2.3 ถึง 10.0.2.5 ซึ่งแทน name server ของ host ไม่เกินสามตัวตามลำดับ อ่านค่าของ host ใหม่ทุกครั้งที่เริ่มถาม จึงใช้ได้ต่อเมื่อ host เปลี่ยน network

**ปลายทาง**

| ปลายทาง | ผล | Docker (bridge) |
|---|---|---|
| 127.0.0.0/8, 0.0.0.0/8 และ network บน interface loopback ของ host เช่น 10.255.255.254 ของ WSL2 | ปฏิเสธ | ไม่ถึง host |
| 10.0.2.0/24 ยกเว้น DNS | ปฏิเสธ | - |
| multicast, broadcast, IPv6 | ใช้ไม่ได้ | IPv6 ขึ้นกับการตั้งค่า |
| IP อื่นของ host และ LAN | ได้ | ได้ |

รายชื่อ network ของ loopback อ่านใหม่ทุก 1 วินาที ถ้าอ่านไม่ได้ให้ปฏิเสธทุกปลายทาง

**`/etc/resolv.conf` และ `/etc/hosts`**: ไฟล์จริงอยู่บน tmpfs และ mount ทับ จุด mount มาจาก lower layer ชั่วคราวชั้นบนสุด จึงไม่มีร่องรอยใน `upper/` แม้ image ไม่มีไฟล์นี้หรือมีเป็น symlink ถ้า `/etc` ของ image ไม่ใช่โฟลเดอร์ จะไม่ mount ให้

**packet จาก container ไม่น่าเชื่อถือ**: packet ผิดรูป, fragment และต้นทางที่ไม่ใช่ 10.0.2.100 ถูกทิ้ง ถ้า thread ล้มเหลวหรือ panic, rocker เตือน `the network of the container has stopped` แล้ว container ทำงานต่อโดยไม่มี network และ exit code ไม่เปลี่ยน

**`-p` ใน M4**: เพิ่มตัวฟัง port ของ host ใน loop เดิม แล้วเปิด connection เข้า container ด้วย `smoltcp` ส่วนที่เหลือของ `Connection` ใช้ร่วมกันได้ ยังไม่ได้สร้าง

## การ commit layer

1. ลบ `/proc`, `/dev`, `/sys` ว่างที่ rocker สร้างเป็นจุด mount
2. ลบ socket และ xattr `trusted.overlay.*` ยกเว้น `opaque`
3. เดินไฟล์ตามลำดับชื่อ แล้วส่ง tar เข้า SHA-256 โดยไม่เก็บ tar: char device 0/0 เป็น `.wh.<name>`, `opaque` เป็น `.wh..wh..opq`, inode ซ้ำเป็น hard link, xattr เป็น PAX เรียงชื่อ, เวลาเป็นวินาที ไม่ใส่ชื่อ user, `atime` หรือ `ctime`
4. ย้าย `upper/` เป็น `layers/<diffID>/diff` ใน staging

เวลาของโฟลเดอร์รากเป็น 0 เพราะเปลี่ยนทุกครั้งที่เขียน เนื้อหาและ metadata เดียวกันจึงได้ diffID เดียวกัน (โฟลเดอร์ที่ถูกเพิ่มไฟล์มีเวลาใหม่ทุกครั้ง diffID จึงต่างกันระหว่าง build เหมือน Docker) และแตก tar ชุดนั้นกลับแล้วได้ผลเดิม `upper/` ที่ว่างและไม่เปลี่ยน mode ของรากไม่สร้าง layer ชื่อไฟล์จริงที่ขึ้นต้นด้วย `.wh.` เก็บเป็น layer ไม่ได้ ให้ล้มเหลว

image ที่ build เองไม่มี manifest เพราะ digest ของไฟล์ที่บีบอัดเกิดตอน push (`meta.json` ไม่มี `manifest_digest`)

## ถูกยกเลิกหรือล้มเหลว

- ทุกอย่างอยู่ใน `tmp/<random>/` จนขั้นสุดท้าย ย้าย layer, image และชื่อภายใต้ store lock ชื่อเปลี่ยนท้ายสุด (AC-006-3)
- `INT`, `TERM` หรือ `HUP` ครั้งแรกหยุดขั้นที่กำลังทำทันที ลบ staging และจบด้วย `128 + signal`
- ข้อยกเว้น: ระหว่างคิด diffID จะรอให้เสร็จก่อนจึงหยุด และระหว่าง pull base image process จบทันทีเหมือน `rocker pull`
- ถูก `kill -9`: PID 1 ตายตาม และคำสั่งถัดไปลบ cgroup `build-<random>` กับ `tmp/<random>`

**กัน `rmi`**: `tmp/<random>/uses.json` เก็บ layer ของ base การลบ layer นับรายการนี้ด้วย ลบชื่อหรือ image ของ base ได้ แต่ layer ยังอยู่จน build จบ ถ้า build ล้มเหลว การลบ image ครั้งถัดไปเก็บ layer ที่ไม่มีใครใช้

## `inspect`

`rocker inspect <ชื่อหรือ ID>...` หา container ก่อนแล้วจึง image ผลเป็น JSON array ใช้ชื่อ field ของ Docker และแสดงเฉพาะค่าที่ตั้งไว้

## Error

`rocker build` จบด้วย 1 เมื่อ build ล้มเหลว และ 125 เมื่อใช้คำสั่งผิดรูปแบบ ข้อความจาก Dockerfile ขึ้นต้นด้วย `Dockerfile:<บรรทัด>:`

## ตรวจว่าไม่ปิดทาง M2b-M4

| ความต้องการ | ทำไมทำได้ |
|---|---|
| layer cache (M2b) | แต่ละขั้นมี layer แม่, คำสั่งที่แทนค่าแล้ว และรายชื่อไฟล์ก่อนเริ่มทำ ใช้เป็น key ได้; ต้องย้าย layer เข้า `layers/` ทีละขั้นและให้ดัชนี cache เป็นผู้อ้าง |
| multi-stage (M2b) | `build` เก็บสถานะของ stage ไว้ใน struct เดียว และ parser ให้รายการคำสั่งที่ตัดเป็น stage ได้ |
| `COPY --from` (M2b) | งานคัดลอกรับ path ของราก; ต้อง mount layer ของต้นทางใน init ก่อน `pivot_root` |
| `ADD` (M2c) | ใช้งานคัดลอกเดิม และแตก tar ด้วยตัวแตก layer ที่มีอยู่ |
| heredoc (M2c) | parser รู้ตำแหน่งแล้ว เหลือเก็บเนื้อหา |
| `ONBUILD` (M2c) | parser แยกคำสั่งเดี่ยวได้ |
| `RUN --mount` (M2d) | mount เพิ่มใน init หลัง overlay; ต้องลบจุด mount ที่สร้างเหมือน `/proc` |
| `-p` (M4) | ดูหัวข้อ Network |

## การทดสอบ

| ชุด | สิทธิ์ | ครอบคลุม |
|---|---|---|
| unit test | ผู้ใช้ปกติ | parser, ตัวแปร, `.dockerignore`, mode, config, การเปิดไฟล์ใน context รวมกรณี rename พร้อมกัน, packet สุ่มและผิดรูป, ปลายทางต้องห้าม, ขีดจำกัด |
| `tests/pack.rs` | ผู้ใช้ปกติ | layer ไปกลับ, layer ของ build ที่ยังรัน |
| `tests/build.rs` | user namespace | 31 กรณีจาก `tests/common/builds.rs` |
| `tests/network.rs` | user namespace | 14 กรณีจาก `tests/common/network.rs` กับ server ในเครื่อง |
| `tests/network_root.rs` | root | 14 กรณีเดิม และอีก 2 กรณี: ค่าของ host ไม่เปลี่ยน, ผู้ใช้อื่นใช้ network ได้ |
| `tests/live_network.rs` | ใดก็ได้ และอินเทอร์เน็ต | ชุดอ้างอิงเต็ม, `apk add` และ HTTPS ไม่รันใน CI |
| `tests/m2a_root.rs` | root | 31 กรณีเดิม และอีก 4 กรณี: เจ้าของไฟล์, กลุ่มเสริมจาก image, สิทธิ์ของ `RUN`, layer ตรงกับ digest |

ยังไม่ได้ทดสอบ: disk เต็มระหว่าง build และ network ขณะ host เปลี่ยน network หรือใช้ VPN

## ความเสี่ยง

| ความเสี่ยง | การรับมือ |
|---|---|
| ช่องโหว่ในตัวอ่าน packet ซึ่งรันเป็น root | Rust ที่ไม่มี `unsafe` ในส่วนนี้, test ป้อน packet สุ่ม, จับ panic |
| บริการบน host ที่ฟังทุก IP เห็น container เป็น IP ของ host เอง | เหมือนโปรแกรมทั่วไปบน host ห้ามใช้ IP ต้นทางเป็นการยืนยันตัวตน |
| CPU และหน่วยความจำของ thread network (buffer สูงสุดราว 128 MiB) ไม่นับใน cgroup ของ container | จำกัดจำนวน connection; ต้องพิจารณาอีกครั้งใน REQ-017 |
| LAN ที่ใช้ 10.0.2.0/24 เข้าถึงไม่ได้ | ระบุใน readme |
| ตัวแยก Dockerfile ต่างจาก Docker ในกรณีขอบ | ตาราง test ต่อกติกา และเทียบกับ Docker เมื่อ daemon เปิด |
| overlayfs เก็บข้อมูลภายในที่ไม่รู้จักใน `upper/` | ลบ xattr ทั้งกลุ่ม ปิด `redirect_dir`, `metacopy` และ `index` |
| user namespace มี UID เดียว จึงตรวจเจ้าของไฟล์ไม่ได้ | test ใน `tests/m2a_root.rs` |
