# rocker v1: container software ที่ build และรัน Dockerfile ได้

สถานะ: อนุมัติแล้ว
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: คำขอของผู้ใช้ (ด้านล่าง), [Dockerfile reference](https://docs.docker.com/reference/dockerfile/), [Build context](https://docs.docker.com/build/concepts/context/), [Cache invalidation](https://docs.docker.com/build/cache/invalidation/), [Running containers](https://docs.docker.com/engine/containers/run/), [OCI image layer spec](https://github.com/opencontainers/image-spec/blob/main/layer.md)

> "อยากจะสร้าง Container software เหมือน docker แต่อยากให้ใช้ภาษา rust โดยใน version แรก อยากให้สามารถทำงานกับ Dockerfile และสามารถพื้นฐานทั่วไปก่อน"

ผู้ใช้ยืนยันเพียง 4 เรื่อง: คล้าย Docker, เขียนด้วย Rust, ใช้ Dockerfile ได้ และมีความสามารถพื้นฐาน ต่อมาเมื่อ 2026-12-30 ผู้ใช้สั่งให้ทำตามแผนที่แนะนำ ทั้งขอบเขต milestone และค่าที่แนะนำ และสั่งเพิ่มให้รองรับ multi-stage build, ทุกคำสั่งของ Dockerfile, heredoc และ `RUN --mount` รายละเอียดและส่วนที่ผู้ใช้ยังไม่ได้ยืนยันอยู่ใน [การตัดสินใจ](#การตัดสินใจ) ส่วนตัวเลขเกณฑ์ทดสอบใน AC เป็นค่าที่ทีมกำหนดเอง ปรับได้

## ปัญหาและเป้าหมาย

- **ผู้ใช้**: นักพัฒนาที่คุ้นกับ Docker CLI และมี Dockerfile อยู่แล้ว (สมมติฐาน)
- **ความต้องการ**: มีเครื่องมือของตัวเองที่เขียนด้วย Rust ซึ่งรับ Dockerfile แล้วได้ container ที่ใช้งานได้
- **สำเร็จเมื่อ**: build [Dockerfile อ้างอิง](#dockerfile-อ้างอิง) รัน เรียกผ่าน HTTP ดู log หยุด และลบได้ด้วย rocker ล้วนๆ และ AC ของ REQ ระดับ must ผ่านทั้งหมด

## ข้อกำหนดตั้งต้น

A1-A6 และ kernel ขั้นต่ำใน A7 ผู้ใช้เห็นชอบแล้ว ส่วนที่เหลือของ A7 ยังเป็นสมมติฐาน

| รหัส | ข้อกำหนด | คำถาม |
|---|---|---|
| A1 | รันบน Linux เท่านั้น ผู้ใช้ Windows ใช้ผ่าน WSL2 | Q1 |
| A2 | เขียนส่วน runtime เองใน Rust ไม่ห่อ `runc` | Q2 |
| A3 | v1 ต้องรันด้วยสิทธิ์ root ส่วน rootless ทำภายหลัง | Q3 |
| A4 | เป็น CLI ไม่มี daemon | Q4 |
| A5 | เป็นโปรเจกต์ส่วนตัว/เพื่อเรียนรู้ ไม่ใช่ production | Q5 |
| A6 | ชื่อคำสั่งและ flag ตาม Docker และพฤติกรรมที่เอกสารนี้ไม่ได้ระบุให้ยึดตาม Docker | Q6 |
| A7 | รองรับเฉพาะ `linux/amd64` และ host ที่ใช้ Linux kernel 6.8 ขึ้นไปกับ cgroup v2 | Q7 |

## ขอบเขต

### Milestone

แต่ละขั้นใช้งานได้จริงเมื่อจบ v1 เสร็จเมื่อจบ M4 (ยุบ M5 แล้ว เพราะ REQ-020 ย้ายเข้า M4)

| ขั้น | ใช้ทำอะไรได้เมื่อจบ | REQ |
|---|---|---|
| M1 | ดึง image สาธารณะมารันแบบ foreground และลบได้ (ยังไม่รับประกัน network) โดยลดสิทธิ์ของ root ใน container แล้ว | 001, 002, 003, 004, 005, 018 |
| M2 | build Dockerfile ที่ใช้คำสั่งใดก็ได้ แล้วรันผลลัพธ์ (ผลตอนรันของ `HEALTHCHECK` และ `VOLUME` ตามมาใน M3 และ M4) | M2a-M2d ด้านล่าง |
| M3 | รัน container เบื้องหลัง ดูแล และตรวจสุขภาพได้ | 012, 013, 014, 023 |
| M4 | ใช้กับงาน dev จริง: เปิด port ให้ host และ LAN, bind mount, volume, จำกัดทรัพยากร | 015, 016, 017, 020, 024 |

M2 แบ่งเป็นขั้นย่อย M2 เสร็จเมื่อครบทุกขั้น

| ขั้น | ใช้ทำอะไรได้เมื่อจบ | REQ |
|---|---|---|
| M2a | build Dockerfile แบบ stage เดียว รวมชุดอ้างอิง (ทุกครั้งทำใหม่ทุกขั้น) และตรวจ metadata | 006, 007, 008, 010, 011, 025 |
| M2b | build ซ้ำโดยใช้ cache และ build แบบ multi-stage | 009, 019 |
| M2c | ใช้ได้ครบทุกคำสั่ง รวม heredoc | 021, 022, 026 |
| M2d | ใช้ `RUN --mount` ทุก type และล้าง build cache | 027, 028, 029 |

สิ่งที่ยังไม่ถึงขั้นย่อยของตัวเอง ให้ build ล้มเหลวตาม REQ-010

### ไม่ทำใน v1

- Compose, Swarm, restart policy, การตั้ง health check จาก `run` (`--health-*`)
- build หลาย stage ขนานกัน, multi-platform, remote cache
- flag และไวยากรณ์ Dockerfile ที่ระบุว่า "ยังไม่รองรับ" ใน[ตารางด้านล่าง](#dockerfile-ที่รองรับ) (Q12-Q16)
- การแก้ค่า Windows, `.wslconfig`, portproxy หรือ firewall ของ Windows ให้ผู้ใช้ (มีคู่มือแทน ตาม AC-015-13)
- `push`, `login` และ registry ที่ต้องยืนยันตัวตน
- `save`/`load`/`commit`, Docker Engine API, และการใช้ image หรือ container ร่วมกับ Docker ที่ติดตั้งอยู่
- network ที่ผู้ใช้สร้างเอง, การเรียก container อื่นด้วยชื่อ, publish แบบ UDP หรือช่วง port, IPv6
- Windows container, macOS, `linux/arm64`, rootless
- การรับประกันความปลอดภัยเมื่อรัน image ที่ไม่น่าเชื่อถือ

## Dockerfile ที่รองรับ

ทั้ง 18 คำสั่งใน Dockerfile reference เป็น must และ build ได้เมื่อจบ M2

| คำสั่ง | ขอบเขต | มีผลตั้งแต่ |
|---|---|---|
| `FROM` | หนึ่งหรือหลาย stage, `AS <ชื่อ>`, `FROM <stage>`, `FROM scratch`, `--platform` ที่ได้ผลเป็น `linux/amd64` (REQ-019); ไม่ระบุ tag หมายถึง `latest`; ใช้ image ในเครื่องก่อน ไม่มีจึง pull | M2 |
| `RUN` | shell form, exec form, heredoc (REQ-026) และ `--mount` ทุก type (REQ-027, REQ-028) | M2 |
| `COPY` | ไฟล์ โฟลเดอร์ หลายต้นทาง wildcard, heredoc, `--chown`, `--chmod`, `--from=<stage หรือ image>` | M2 |
| `ADD` | ไฟล์ในเครื่อง, แตก tar ในเครื่อง, HTTP(S) URL (REQ-021), heredoc, `--chown` และ `--chmod` | M2 |
| `WORKDIR` `ENV` `ARG` `USER` | รวม `ARG` ก่อน `FROM` และ `--build-arg` | M2 |
| `CMD` `ENTRYPOINT` `SHELL` | `CMD` และ `ENTRYPOINT` ใช้ได้ทั้ง shell form และ exec form; `SHELL` เปลี่ยน shell ของ shell form | M2 |
| `EXPOSE` `LABEL` `MAINTAINER` | บันทึกเป็น metadata; `EXPOSE` ไม่เปิด port เอง | M2 |
| `ONBUILD` | ทำงานเมื่อ image ถูกใช้เป็น base (REQ-022) | M2 |
| `STOPSIGNAL` | ใช้โดย `stop` (REQ-012) | M3 |
| `HEALTHCHECK` | ตรวจตามรอบและแสดงสถานะ (REQ-023) | M3 |
| `VOLUME` | สร้าง anonymous volume ตอนรัน (REQ-024) | M4 |

ก่อนถึง milestone ที่มีผล `HEALTHCHECK` และ `VOLUME` ถูกบันทึกลง image พร้อมคำเตือนตาม AC-010-5 เมื่อถึง milestone แล้ว image เดิมต้องมีผลโดยไม่ต้อง build ใหม่

flag และไวยากรณ์ต่อไปนี้ผู้ใช้เห็นชอบให้ไว้หลัง v1 ให้ build ล้มเหลวตาม REQ-010

| flag หรือไวยากรณ์ | สถานะ | คำถาม |
|---|---|---|
| `FROM --platform` ที่ได้ผลเป็น platform อื่น | ยังไม่รองรับ | Q12 |
| `ADD` จาก Git, การยืนยันตัวตนของ `ADD` จาก URL และ flag ของ `ADD`: `--checksum`, `--unpack`, `--keep-git-dir`, `--link`, `--exclude` | ยังไม่รองรับ | Q13 |
| `RUN --network`, `RUN --security` | ยังไม่รองรับ | Q14 |
| `COPY --link`, `--parents`, `--exclude`, named context (`--build-context`), `# escape=` ที่ไม่ใช่ `\` และ flag อื่นที่ไม่ได้ระบุ | ยังไม่รองรับ | Q15 |

ไวยากรณ์ร่วม: comment, ต่อบรรทัดด้วย `\`, ชื่อคำสั่งไม่สนตัวพิมพ์เล็กใหญ่, แทนค่า `$v`, `${v}`, `${v:-word}`, `${v-word}`, `${v:+word}`, `${v+word}` ส่วน directive `# syntax=` และ `# check=` ให้เตือนแล้วทำต่อ

## Dockerfile อ้างอิง

v1 ต้อง build และรันชุดนี้ได้ (ยังไม่ได้ทดลอง ให้ `tester` build ด้วย Docker ยืนยันก่อนใช้เป็นเกณฑ์)

```dockerfile
ARG ALPINE_VERSION=3.22
FROM alpine:${ALPINE_VERSION}
ARG APP_VERSION=dev
ENV APP_VERSION=${APP_VERSION}
LABEL org.opencontainers.image.title="rocker-hello"
WORKDIR /srv/www
RUN apk add --no-cache busybox-extras \
 && adduser -D -u 10001 app
COPY --chown=app:app public/ ./
RUN echo "version=${APP_VERSION}" > version.txt
USER app
EXPOSE 8080
ENTRYPOINT ["httpd"]
CMD ["-f", "-p", "8080", "-h", "/srv/www"]
```

Build context:

| ไฟล์ | เนื้อหา |
|---|---|
| `Dockerfile` | ตามด้านบน |
| `.dockerignore` | `public/*.secret` |
| `public/index.html` | `hello rocker` |
| `public/token.secret` | ข้อความใดก็ได้ ต้องไม่อยู่ใน image |

## Requirement

AC ทุกข้อรันบน host ตาม A1 และ A7 ด้วยสิทธิ์ root เว้นแต่ระบุเป็นอย่างอื่น "ล้มเหลว" หมายถึง exit code ไม่ใช่ 0 และมีข้อความบอกสาเหตุทาง stderr

### M1: ดึงและรัน image

#### REQ-001 ดึง image สาธารณะ (must)

ในฐานะนักพัฒนา ฉันต้องการดึง image จาก registry สาธารณะ เพื่อนำมารันหรือใช้เป็น base image

- **AC-001-1** Given เครื่องต่ออินเทอร์เน็ตและยังไม่มี image, When `rocker pull alpine:3.22`, Then exit 0 และ image ปรากฏใน `rocker images`
- **AC-001-2** Given ชื่อที่ไม่มี tag, When `rocker pull alpine`, Then ได้ `alpine:latest` จาก Docker Hub
- **AC-001-3** Given image สาธารณะบน registry อื่นที่ไม่ต้อง login, When pull ด้วยชื่อเต็มที่มี host, Then สำเร็จ
- **AC-001-4** Given tag ที่ไม่มีอยู่, When pull, Then ล้มเหลว ข้อความมีชื่อ image และ `rocker images` ไม่เปลี่ยน
- **AC-001-5** Given เนื้อหาที่ได้รับไม่ตรงกับ digest, When pull, Then ล้มเหลวและไม่มี image นั้นให้ใช้
- **AC-001-6** Given pull ถูกขัดจังหวะกลางทาง, When pull ซ้ำ, Then สำเร็จโดยไม่ต้องล้างข้อมูลเอง
- **AC-001-7** Given image ไม่มีรุ่น `linux/amd64`, When pull, Then ล้มเหลวและข้อความระบุ platform ที่ต้องการ
- **AC-001-8** Given registry ตอบว่าเกินโควตา (HTTP 429), When pull, Then ล้มเหลวและข้อความระบุว่าเกิดจาก rate limit

#### REQ-002 รัน container แบบ foreground (must)

ในฐานะนักพัฒนา ฉันต้องการรันคำสั่งใน container ที่แยกจาก host เพื่อใช้โปรแกรมโดยไม่กระทบเครื่อง

Option: `--rm`, `--name`, `-e`, `-w`, `-u`, `-i`, `-t`, `--entrypoint`

- **AC-002-1** Given มี `alpine:3.22`, When `rocker run --rm alpine:3.22 cat /etc/alpine-release`, Then แสดงเลขรุ่นที่ขึ้นต้นด้วย `3.22` และ exit 0
- **AC-002-2** Given image ไม่อยู่ในเครื่อง, When run, Then pull ให้แล้วรัน
- **AC-002-3** Given container ที่รัน `sh`, When สั่ง `ps` ข้างใน, Then เห็นเฉพาะ process ใน container และคำสั่งหลักเป็น PID 1
- **AC-002-4** Given container เขียนไฟล์ `/probe`, When จบการทำงาน, Then ไม่มี `/probe` บน host, ใน image, หรือใน container อื่นจาก image เดียวกัน
- **AC-002-5** Given container, When เปลี่ยน hostname ข้างใน, Then hostname ของ host ไม่เปลี่ยน
- **AC-002-6** Given คำสั่งใน container จบด้วยรหัส 3, When run แบบ foreground, Then rocker จบด้วยรหัส 3
- **AC-002-7** Given option ผิด / คำสั่งที่เรียกใช้ไม่ได้ (`/etc`) / คำสั่งที่ไม่มีอยู่, When run, Then exit code เป็น 125 / 126 / 127 ตามลำดับ
- **AC-002-8** Given image ที่มี `ENTRYPOINT` แบบ exec form และ `CMD`, When run พร้อมอาร์กิวเมนต์ท้าย, Then อาร์กิวเมนต์แทนที่ `CMD` และต่อท้าย `ENTRYPOINT`
- **AC-002-9** Given image ที่กำหนด `ENV`, `WORKDIR`, `USER`, When run โดยใช้ `-e`, `-w`, `-u`, Then ค่าจาก option มีผลเหนือค่าใน image
- **AC-002-10** Given terminal, When `rocker run --rm -it alpine:3.22 sh`, Then พิมพ์คำสั่งโต้ตอบได้ และหลังออก terminal ของ host ใช้งานได้ตามเดิม
- **AC-002-11** Given ใช้ `--rm`, When container จบด้วยรหัสใดก็ตาม, Then ไม่ปรากฏใน `rocker ps -a`
- **AC-002-12** Given run แบบ foreground ไม่มี `-t` และคำสั่งใน container ไม่สนใจ SIGINT กับ SIGTERM, When `rocker run` ได้รับ Ctrl+C หรือ SIGTERM ครั้งที่ 1 และ 2, Then ส่งต่อให้ container และ container ยังรันอยู่; When ได้รับครั้งที่ 3 (นับสองแบบรวมกัน), Then container ถูกบังคับหยุดภายใน 2 วินาที และ rocker จบด้วย 137
- **AC-002-13** Given run แบบ foreground, When ปิด terminal, Then container หยุดภายใน 12 วินาทีแม้คำสั่งข้างในไม่สนใจ SIGHUP และ `ps -a` ไม่แสดงว่ากำลังรัน

เมื่อใช้ `-t` การกด Ctrl+C ส่งเข้า container โดยตรงเหมือน Docker จึงไม่นับใน AC-002-12 ส่วน SIGTERM ที่ส่งถึง `rocker run` ยังนับ

ข้อจำกัดที่ผู้ใช้รับทราบ: AC-002-13 ต่างจาก Docker ซึ่ง container อยู่ต่อได้เพราะมี daemon ดูแล ต้องระบุในคู่มือ และให้ใช้ `run -d` (M3) เมื่อต้องการให้รันต่อ

#### REQ-003 ดูและลบ image กับ container (must)

ในฐานะนักพัฒนา ฉันต้องการดูและลบสิ่งที่ rocker เก็บไว้ เพื่อควบคุมพื้นที่ดิสก์

- **AC-003-1** Given มี image, When `rocker images`, Then แสดงชื่อ, tag, ID, เวลาสร้าง และขนาดของแต่ละ image
- **AC-003-2** Given มี container ที่รันอยู่และที่จบแล้ว, When `rocker ps`, Then แสดงเฉพาะที่รันอยู่ และ `rocker ps -a` แสดงทั้งหมด พร้อม ID, ชื่อ, image, คำสั่ง และสถานะ (ที่จบแล้วมี exit code)
- **AC-003-3** Given container ที่จบแล้ว, When `rocker rm <ชื่อหรือ ID>`, Then หายจาก `ps -a`
- **AC-003-4** Given container ที่รันอยู่, When `rm` ไม่มี `-f`, Then ล้มเหลวและ container รันต่อ; When ใช้ `-f`, Then หยุดและถูกลบ
- **AC-003-5** Given image ที่มี container ใช้อยู่ไม่ว่าสถานะใด, When `rocker rmi`, Then ล้มเหลว ข้อความระบุ container นั้น และ image ยังอยู่
- **AC-003-6** Given image สองตัวใช้ layer ร่วมกัน, When ลบตัวหนึ่ง, Then อีกตัวยังรันได้
- **AC-003-7** Given ไม่มีข้อมูล, When `images` หรือ `ps`, Then exit 0 และไม่มีรายการ

#### REQ-004 ตรวจความพร้อมและแจ้งข้อผิดพลาด (must)

ในฐานะนักพัฒนา ฉันต้องการรู้ว่าทำไมคำสั่งใช้ไม่ได้ เพื่อแก้ได้โดยไม่ต้องอ่านโค้ด

- **AC-004-1** Given ผู้ใช้ที่ไม่ใช่ root, When ใช้คำสั่งที่ต้องใช้ root, Then ล้มเหลว ข้อความบอกว่าต้องใช้ root และไม่มีข้อมูลเปลี่ยน
- **AC-004-2** Given ผู้ใช้ที่ไม่ใช่ root, When `rocker --help` หรือ `rocker --version`, Then exit 0
- **AC-004-3** Given host ขาดความสามารถที่จำเป็น (เช่น ไม่มี cgroup v2), When run, Then ล้มเหลวและข้อความระบุสิ่งที่ขาด
- **AC-004-4** Given ชื่อหรือ ID ที่ไม่มีอยู่, When ใช้กับคำสั่งที่รับ container หรือ image ในเครื่อง, Then ล้มเหลวและข้อความมีค่าที่ผู้ใช้ป้อน
- **AC-004-5** Given host ใช้ kernel ต่ำกว่า 6.8, When run, Then exit 125 ข้อความระบุรุ่นที่ใช้อยู่และรุ่นขั้นต่ำ และไม่สร้าง container

#### REQ-005 ไม่ทิ้งทรัพยากรค้างและสถานะตรงความจริง (must)

ในฐานะนักพัฒนา ฉันต้องการให้ rocker เก็บกวาดหลังใช้งาน เพื่อไม่ให้เครื่องเสียหรือต้อง reboot

- **AC-005-1** Given บันทึกรายการ mount, cgroup และ network interface ของ host ไว้, When รัน `run --rm` 20 ครั้งติดกัน, Then ไม่มีรายการของ container เหล่านั้นเหลืออยู่
- **AC-005-2** Given process หลักของ container ถูก `kill -9` จาก host, When `rocker ps -a`, Then สถานะไม่ใช่กำลังรัน และ `rm` สำเร็จ
- **AC-005-3** Given container รันอยู่แล้ว host หรือ WSL2 restart, When `rocker ps -a`, Then container ไม่แสดงว่ากำลังรัน และ `rm` สำเร็จ
- **AC-005-4** Given สั่ง `run` 5 คำสั่งพร้อมกันจาก image เดียวกัน, When ทุกคำสั่งจบ, Then ทุกตัวสำเร็จและ `ps -a` มีครบ 5 รายการที่ ID ไม่ซ้ำ

#### REQ-018 ลดสิทธิ์ของ root ใน container (must)

ในฐานะนักพัฒนา ฉันต้องการให้ process ใน container มีสิทธิ์น้อยกว่า root ของ host เพื่อลดความเสียหายจากความผิดพลาด

- **AC-018-1** Given container รันเป็น root, When สั่ง `mount -t tmpfs none /mnt` ข้างใน, Then ไม่ได้รับอนุญาต
- **AC-018-2** Given container รันเป็น root, When เปลี่ยนเวลาระบบหรือเขียนค่า kernel ใต้ `/proc/sys/kernel`, Then ไม่สำเร็จและค่าบน host ไม่เปลี่ยน
- **AC-018-3** Given container รันเป็น root, When ทำ AC ของ REQ-007 และ REQ-011, Then ยังผ่านทั้งหมด (ตรวจเมื่อจบ M2a เพราะ REQ ทั้งสองอยู่ใน M2)
- **AC-018-4** Given container รันเป็น root, When พยายามอ่านหรือเขียนดิสก์ของ host รวมถึงผ่าน device node ที่สร้างเองข้างใน, Then ไม่สำเร็จ
- **AC-018-5** Given container รันเป็น root, When `chown` ไฟล์และเปลี่ยนไปเป็นผู้ใช้อื่นด้วย `su`, Then สำเร็จ
- **AC-018-6** Given container รันเป็น root, When อ่านค่า `CapEff` และ `CapBnd` ใน `/proc/self/status`, Then ไม่มี capability นอกชุดเริ่มต้นของ Docker (`AUDIT_WRITE`, `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `KILL`, `MKNOD`, `NET_BIND_SERVICE`, `NET_RAW`, `SETFCAP`, `SETGID`, `SETPCAP`, `SETUID`, `SYS_CHROOT`) มีน้อยกว่าได้

### M2: build Dockerfile

#### REQ-006 build image (must)

ในฐานะนักพัฒนา ฉันต้องการ build image จาก Dockerfile เดิม เพื่อใช้ rocker ได้โดยไม่ต้องเขียนไฟล์ใหม่

- **AC-006-1** Given ชุดไฟล์อ้างอิง, When `rocker build -t rocker-hello:1 .`, Then exit 0 และ `rocker images` มี `rocker-hello:1`
- **AC-006-2** Given Dockerfile ชื่ออื่น, When ระบุ `-f <path>`, Then ใช้ไฟล์นั้น
- **AC-006-3** Given `RUN` ที่จบด้วยรหัสไม่ใช่ 0, When build, Then ล้มเหลว ข้อความมีเลขบรรทัด คำสั่ง และ exit code และ tag เดิม (ถ้ามี) ยังชี้ image เดิม
- **AC-006-4** Given กำลัง build, When แต่ละขั้นทำงาน, Then แสดงลำดับขั้น คำสั่ง และ output ของ `RUN` ก่อน build จบ
- **AC-006-5** Given ไม่มี Dockerfile, ไฟล์ว่าง หรือไม่มี `FROM`, When build, Then ล้มเหลวและข้อความระบุสาเหตุ
- **AC-006-6** Given image ที่ build ด้วย rocker, When ใช้ชื่อนั้นใน `FROM` ของ Dockerfile อื่น, Then build สำเร็จโดยไม่ติดต่อ registry

#### REQ-007 ความหมายของคำสั่ง Dockerfile (must)

ในฐานะนักพัฒนา ฉันต้องการให้คำสั่งในตารางให้ผลเหมือน Docker เพื่อเชื่อถือ image ที่ได้

- **AC-007-1** Given image อ้างอิง, When อ่านไฟล์และ metadata ใน container, Then `version.txt` มี `version=dev`, ผู้ใช้คือ UID 10001, `index.html` เป็นของ UID 10001 และ working directory คือ `/srv/www`
- **AC-007-2** Given ใช้ `--build-arg APP_VERSION=2.0`, When build ชุดอ้างอิง, Then `version.txt` มี `version=2.0`
- **AC-007-3** Given `ARG` ก่อน `FROM` ที่ไม่ได้ประกาศซ้ำใน stage, When อ้างใน `RUN`, Then ได้ค่าว่าง
- **AC-007-4** Given `ENV` และ `ARG` ชื่อเดียวกัน, When อ้างใน `RUN`, Then ได้ค่าจาก `ENV`
- **AC-007-5** Given `ARG` ที่ไม่ได้ส่งต่อเป็น `ENV`, When ดู environment ของ container, Then ไม่มีตัวแปรนั้น
- **AC-007-6** Given `WORKDIR /a` ตามด้วย `WORKDIR b`, When `RUN pwd`, Then ได้ `/a/b` และโฟลเดอร์ถูกสร้างให้
- **AC-007-7** Given `COPY dir/ /dst/`, When build, Then คัดลอกเนื้อหาใน `dir` ไม่ใช่ตัวโฟลเดอร์ และรวมกับไฟล์เดิมใน `/dst`
- **AC-007-8** Given `COPY f /x` และ `COPY f /y/` ที่ปลายทางยังไม่มี, When build, Then ได้ไฟล์ `/x` และ `/y/f`
- **AC-007-9** Given `COPY` ไม่มี `--chown` หลัง `USER app`, When build, Then ไฟล์เป็นของ UID/GID 0
- **AC-007-10** Given `COPY` หลายต้นทางโดยปลายทางไม่ลงท้ายด้วย `/`, When build, Then ล้มเหลวพร้อมเลขบรรทัด
- **AC-007-11** Given `CMD` หรือ `ENTRYPOINT` หลายบรรทัด, When run, Then บรรทัดสุดท้ายของแต่ละคำสั่งมีผล
- **AC-007-12** Given `ENTRYPOINT` แบบ shell form, When run พร้อมอาร์กิวเมนต์, Then ไม่ใช้ `CMD` และอาร์กิวเมนต์นั้น
- **AC-007-13** Given `RUN rm` ลบไฟล์ที่มาจาก base image, When run, Then ไม่พบไฟล์นั้น และ base image ยังมีไฟล์อยู่
- **AC-007-14** Given `SHELL ["/bin/sh", "-ec"]`, When `RUN false; true`, Then build ล้มเหลว และ `CMD` แบบ shell form ที่อยู่หลัง `SHELL` รันผ่าน `/bin/sh -ec`
- **AC-007-15** Given `SHELL` ที่ไม่ใช่ JSON array, When build, Then ล้มเหลวพร้อมเลขบรรทัด
- **AC-007-16** Given `MAINTAINER someone`, When build, Then สำเร็จ มีคำเตือนว่าคำสั่งเลิกใช้แล้ว และ `rocker inspect` แสดง `someone` เป็นผู้จัดทำ
- **AC-007-17** Given `COPY --chmod=750 f /f`, When build, Then `/f` มี mode 750; Given `--chmod=u=rwX,go=rX` กับโฟลเดอร์, Then โฟลเดอร์เป็น 755 และไฟล์ที่ไม่มีสิทธิ์ execute เป็น 644
- **AC-007-18** Given `STOPSIGNAL` เป็นชื่อ (`SIGINT`) หรือเลข (`2`), When build, Then สำเร็จ; Given ค่าที่ไม่ใช่ signal, Then ล้มเหลวพร้อมเลขบรรทัด
- **AC-007-19** Given `VOLUME /data` ตามด้วย `RUN echo x > /data/f`, When build, Then image มี `/data/f` (ตาม BuildKit ส่วน builder รุ่นเก่าของ Docker จะทิ้งไฟล์นี้)
- **AC-007-20** Given `VOLUME ["/a", "/b"]` หรือ `VOLUME /a /b`, When build, Then `rocker inspect` แสดงทั้งสอง path
- **AC-007-21** Given `HEALTHCHECK` หลายบรรทัด, When build, Then `rocker inspect` แสดงเฉพาะบรรทัดสุดท้าย; Given option ผิด เช่น `--interval=abc`, Then ล้มเหลวพร้อมเลขบรรทัด
- **AC-007-22** Given `ARG TARGETARCH` ใน stage โดยไม่ส่ง `--build-arg`, When อ้างใน `RUN`, Then ได้ `amd64`

#### REQ-008 build context และ `.dockerignore` (must)

ในฐานะนักพัฒนา ฉันต้องการคุมว่าไฟล์ใดเข้า build ได้ เพื่อไม่ให้ไฟล์ลับหรือไฟล์ขยะติดไปใน image

- **AC-008-1** Given ชุดอ้างอิง, When build, Then image ไม่มี `token.secret`
- **AC-008-2** Given `.dockerignore` มี `*.md` ตามด้วย `!README.md`, When `COPY . /src/`, Then `/src` มี `README.md` แต่ไม่มี `.md` อื่นที่ราก (บรรทัดสุดท้ายที่ตรงเป็นตัวตัดสิน)
- **AC-008-3** Given รูปแบบ `**/tmp`, บรรทัดว่าง และบรรทัดที่ขึ้นต้นด้วย `#`, When build, Then ตัด `tmp` ทุกระดับ และข้ามบรรทัดว่างกับ comment
- **AC-008-4** Given `COPY ../x /x` หรือ symlink ที่ชี้ออกนอก context, When build, Then เนื้อหาไฟล์นอก context ไม่เข้า image
- **AC-008-5** Given ต้นทางของ `COPY` ไม่มีอยู่หรือถูก ignore, When build, Then ล้มเหลวพร้อมเลขบรรทัดและชื่อต้นทาง
- **AC-008-6** Given `.dockerignore` ระบุ `Dockerfile`, When build, Then build ยังทำงาน แต่ `COPY . .` ไม่คัดลอก `Dockerfile`

#### REQ-009 layer cache (must)

ในฐานะนักพัฒนา ฉันต้องการให้ build ซ้ำข้ามขั้นที่ไม่เปลี่ยน เพื่อไม่ต้องรอทุกขั้นใหม่

- **AC-009-1** Given build สำเร็จแล้วและไม่มีอะไรเปลี่ยน, When build ซ้ำ, Then `RUN` และ `COPY` ทุกขั้นแสดงว่าใช้ cache และได้ image ID เดิม
- **AC-009-2** Given แก้เนื้อหา `index.html`, When build, Then ขั้นก่อน `COPY` ใช้ cache ส่วน `COPY` และขั้นถัดไปทำใหม่
- **AC-009-3** Given เปลี่ยนเฉพาะ mtime ของไฟล์, When build, Then `COPY` ใช้ cache
- **AC-009-4** Given เปลี่ยนค่า `--build-arg` ที่ประกาศไว้, When build, Then cache ใช้ไม่ได้ตั้งแต่ขั้นแรกที่ใช้ค่านั้น
- **AC-009-5** Given มี cache, When ใช้ `--no-cache`, Then `RUN` และ `COPY` ทุกขั้นทำใหม่
- **AC-009-6** Given build ล้มเหลวที่ขั้น N, When แก้แล้ว build ใหม่, Then ขั้นที่สำเร็จก่อน N ใช้ cache

#### REQ-010 แจ้งสิ่งที่ไม่รองรับ (must)

ในฐานะนักพัฒนา ฉันต้องการรู้ทันทีว่า Dockerfile ใช้สิ่งที่ rocker ไม่รองรับ เพื่อไม่ให้ได้ image ที่ผิดแบบเงียบๆ

- **AC-010-1** Given Dockerfile มีคำสั่ง flag หรือไวยากรณ์ที่ไม่รองรับ, When build, Then ล้มเหลวก่อน pull และก่อนรันขั้นใดๆ โดยข้อความมีเลขบรรทัดและชื่อสิ่งที่ไม่รองรับ
- **AC-010-2** Given มีจุดที่ไม่รองรับหลายจุด, When build, Then รายงานครบทุกจุดในครั้งเดียว
- **AC-010-3** Given คำสั่งสะกดผิด เช่น `RUNN`, When build, Then ข้อความบอกว่าไม่รู้จักคำสั่ง ต่างจากกรณีที่รู้จักแต่ไม่รองรับ
- **AC-010-4** (ยกเลิก 2026-12-30 แทนด้วย AC-010-5, REQ-022, REQ-023 และ REQ-024)
- **AC-010-5** Given `HEALTHCHECK` ก่อนจบ M3 หรือ `VOLUME` ก่อนจบ M4 ไม่ว่ามาจาก Dockerfile หรือ image ที่ pull มา, When build หรือ run, Then เตือนทาง stderr ว่าคำสั่งนั้นยังไม่มีผลตอนรัน แล้วทำงานต่อโดยไม่กระทบ exit code
- **AC-010-6** Given REQ-023 หรือ REQ-024 ส่งมอบแล้ว, When build หรือ run image ที่ใช้คำสั่งนั้น, Then ไม่มีคำเตือนตาม AC-010-5

#### REQ-011 container ออกอินเทอร์เน็ตได้ (must)

ในฐานะนักพัฒนา ฉันต้องการให้ `RUN` และ container เข้าถึงอินเทอร์เน็ต เพื่อติดตั้ง package และเรียกบริการภายนอก

- **AC-011-1** Given host ออกอินเทอร์เน็ตได้, When `RUN apk add --no-cache curl`, Then สำเร็จ
- **AC-011-2** Given host ออกอินเทอร์เน็ตได้, When container เรียก URL แบบ HTTPS ด้วยชื่อโดเมน, Then ได้รับการตอบกลับ
- **AC-011-3** Given container สองตัวฟัง port 8080 ภายในพร้อมกัน, When ทั้งคู่รัน, Then ไม่ชนกันเองและไม่ชนกับ port 8080 ของ host

#### REQ-019 multi-stage build (must)

ในฐานะนักพัฒนา ฉันต้องการแยก stage สำหรับ compile ออกจาก stage สุดท้าย เพื่อให้ image มีเฉพาะสิ่งที่ใช้รัน

- **AC-019-1** Given Dockerfile สอง stage ที่ใช้ `COPY --from=<ชื่อ>`, When build, Then image สุดท้ายมีไฟล์ที่คัดลอก แต่ไม่มีไฟล์อื่นของ stage แรก
- **AC-019-2** Given stage ไม่มีชื่อ, When `COPY --from=0`, Then อ้าง stage แรกได้
- **AC-019-3** Given `--from` เป็นลำดับ stage ที่ไม่มีอยู่ เช่น `--from=9`, When build, Then ล้มเหลวพร้อมเลขบรรทัด
- **AC-019-4** Given `FROM scratch` และ binary แบบ static, When build แล้ว run, Then binary ทำงานได้
- **AC-019-5** Given stage ที่สองเขียน `FROM <ชื่อ stage แรก>`, When build, Then stage ที่สองต่อจากไฟล์และ metadata ของ stage แรก
- **AC-019-6** Given `COPY --from=<image>` ที่ไม่ใช่ชื่อ stage, When build, Then คัดลอกไฟล์จาก image นั้นได้ โดย pull ให้ถ้ายังไม่มีในเครื่อง
- **AC-019-7** Given Dockerfile หลาย stage, When `rocker build --target <ชื่อ>`, Then ได้ image ของ stage นั้น และหากไม่มีชื่อนั้นให้ล้มเหลว
- **AC-019-8** Given `FROM --platform=` เป็น `linux/amd64`, `$BUILDPLATFORM` หรือ `$TARGETPLATFORM` (โดยไม่ประกาศ `ARG` ก่อน), When build, Then สำเร็จและได้ผลเหมือนไม่ระบุ
- **AC-019-9** Given `FROM --platform=linux/arm64` หรือค่าอื่นที่ไม่ได้ผลเป็น `linux/amd64`, When build, Then ล้มเหลวก่อน pull พร้อมเลขบรรทัดและ platform ที่ขอ

#### REQ-021 `ADD` (must)

ในฐานะนักพัฒนา ฉันต้องการเพิ่มไฟล์ archive และไฟล์จาก URL ด้วย `ADD` เพื่อใช้ Dockerfile เดิมได้

- **AC-021-1** Given ไฟล์หรือโฟลเดอร์ใน context, When ใช้ `ADD` แทน `COPY` ใน AC-007-7 ถึง AC-007-10, AC-008-4 และ AC-008-5, Then ได้ผลเดียวกัน
- **AC-021-2** Given tar ในเครื่องแบบไม่บีบอัด, gzip, bzip2, xz หรือ zstd, When `ADD` ไปที่ `/dst/`, Then เนื้อหาถูกแตกใน `/dst` และรวมกับไฟล์เดิม
- **AC-021-3** Given ไฟล์ข้อความที่ตั้งชื่อ `a.tar.gz`, When `ADD`, Then คัดลอกเป็นไฟล์ตามเดิม (ตัดสินจากเนื้อหา ไม่ใช่ชื่อ)
- **AC-021-4** Given tar ที่มี path ชี้ออกนอกปลายทาง เช่น `../../x`, When `ADD`, Then ไม่มีไฟล์ถูกเขียนลง host
- **AC-021-5** Given URL แบบ HTTP หรือ HTTPS, When `ADD <url>/f.txt /dst/`, Then ได้ `/dst/f.txt` mode 600; When ปลายทางเป็น `/dst/g`, Then ได้ไฟล์ `/dst/g`
- **AC-021-6** Given URL ของไฟล์ tar, When `ADD`, Then ได้ไฟล์ tar โดยไม่ถูกแตก
- **AC-021-7** Given URL ตอบ 404 หรือเชื่อมต่อไม่ได้, When build, Then ล้มเหลวพร้อมเลขบรรทัดและ URL
- **AC-021-8** Given build แล้วครั้งหนึ่ง, When เนื้อหาที่ URL เปลี่ยนแล้ว build ซ้ำ, Then `ADD` และขั้นถัดไปทำใหม่; When เนื้อหาไม่เปลี่ยน, Then ใช้ cache แม้ `Last-Modified` เปลี่ยน
- **AC-021-9** Given `ADD --chown=10001:10001 --chmod=640` กับไฟล์ในเครื่องหรือ URL, When build, Then ไฟล์เป็นของ 10001:10001 และมี mode 640

#### REQ-022 `ONBUILD` (must)

ในฐานะผู้ทำ base image ฉันต้องการกำหนดคำสั่งที่จะรันใน image ลูก เพื่อไม่ต้องคัดลอกขั้นตอนเดิมไปทุก Dockerfile

- **AC-022-1** Given base มี `ONBUILD COPY app.txt /app.txt` ตามด้วย `ONBUILD RUN cp /app.txt /copy.txt`, When build base, Then ทั้งสองขั้นไม่ทำงาน; When build ลูกที่ `FROM` base นั้น, Then ทำงานตามลำดับทันทีหลัง `FROM` โดยใช้ context ของลูก
- **AC-022-2** Given image ลูกจาก AC-022-1, When ใช้เป็น base ของ image หลาน, Then trigger ไม่ทำงานซ้ำ
- **AC-022-3** Given trigger จบด้วยรหัสไม่ใช่ 0, When build ลูก, Then ล้มเหลวและข้อความระบุ base image กับคำสั่ง trigger
- **AC-022-4** Given `ONBUILD ONBUILD`, `ONBUILD FROM` หรือ `ONBUILD MAINTAINER`, When build, Then ล้มเหลวก่อนเริ่มขั้นแรกพร้อมเลขบรรทัด
- **AC-022-5** Given base ที่ build ด้วย Docker และ pull มาซึ่งมี trigger, When build ลูกด้วย rocker, Then trigger ทำงาน
- **AC-022-6** Given trigger ใน base ใช้ flag ที่ rocker ยังไม่รองรับ, When build ลูก, Then ล้มเหลวก่อนรัน trigger ใดๆ และข้อความระบุ base image กับ flag (ยกเว้นจาก AC-010-1 เพราะต้อง pull ก่อนจึงรู้)

#### REQ-025 ดู metadata ด้วย `inspect` (must)

ในฐานะนักพัฒนา ฉันต้องการดูค่าที่ Dockerfile ตั้งไว้ใน image เพื่อตรวจว่าได้ผลตามที่เขียน

- **AC-025-1** Given image ที่ตั้งค่าด้วย Dockerfile, When `rocker inspect <image>`, Then ได้ JSON ที่ถูกต้อง มีค่าของ `ENV`, `CMD`, `ENTRYPOINT`, `USER`, `WORKDIR`, `EXPOSE`, `LABEL`, `VOLUME`, `STOPSIGNAL`, `HEALTHCHECK`, `ONBUILD`, `SHELL` และผู้จัดทำ เฉพาะค่าที่ตั้งไว้
- **AC-025-2** Given container, When `rocker inspect <container>`, Then ได้ JSON ที่มี ID, ชื่อ, image, สถานะ และ exit code ถ้าจบแล้ว

#### REQ-026 heredoc (must)

ในฐานะนักพัฒนา ฉันต้องการเขียน script และไฟล์หลายบรรทัดใน Dockerfile เพื่อไม่ต้องต่อบรรทัดด้วย `\` หรือสร้างไฟล์แยก

- **AC-026-1** Given `RUN <<EOF` ที่มีหลายคำสั่ง, When build, Then ทุกบรรทัดรันด้วย shell ปัจจุบัน (รวมที่ตั้งด้วย `SHELL`) เป็นขั้นเดียว
- **AC-026-2** Given เนื้อหา `RUN <<EOF` ขึ้นต้นด้วย `#!/usr/bin/env python3` บน image ที่มี Python, When build, Then รันด้วย Python
- **AC-026-3** Given `RUN <<F1 cat > /a && <<F2 cat > /b`, When build, Then `/a` และ `/b` มีเนื้อหาจาก heredoc ของตัวเอง
- **AC-026-4** Given `COPY <<EOF /f`, When build, Then `/f` มีเนื้อหานั้น; Given `COPY <<a.txt <<b.txt /dst/`, Then ได้ `/dst/a.txt` และ `/dst/b.txt`; ใช้ร่วมกับ `--chown` และ `--chmod` ได้
- **AC-026-5** Given `ADD <<EOF /f`, When build, Then ได้ผลเหมือน `COPY <<EOF /f`
- **AC-026-6** Given `<<-EOF`, When build, Then tab ต้นบรรทัดถูกตัด รวมถึงหน้าตัวปิด แต่ space ยังอยู่
- **AC-026-7** Given `ARG FOO=bar` และ `COPY <<EOF /f` ที่มี `$FOO`, When build, Then `/f` มี `bar`; Given ตัวปิดถูก quote (`<<"EOF"` หรือ `<<'EOF'`), Then `/f` มี `$FOO` ตามตัวอักษร
- **AC-026-8** Given `RUN cat <<"EOF" > /f` ที่มี `$FOO`, When build, Then `/f` มี `$FOO` ตามตัวอักษร; Given ไม่ quote, Then ได้ค่าของ `FOO`
- **AC-026-9** Given บรรทัดใน heredoc ที่ขึ้นต้นด้วย `#` หรือชื่อคำสั่ง Dockerfile เช่น `FROM x`, When build, Then ถือเป็นเนื้อหา ไม่ใช่ comment หรือคำสั่งใหม่
- **AC-026-10** Given ไม่มีตัวปิด, When build, Then ล้มเหลวก่อนเริ่มขั้นแรก พร้อมเลขบรรทัดที่เปิด heredoc
- **AC-026-11** Given build แล้ว, When เปลี่ยนเนื้อหา heredoc, Then ขั้นนั้นและขั้นถัดไปทำใหม่

#### REQ-027 `RUN --mount` แบบ bind, cache และ tmpfs (must)

ในฐานะนักพัฒนา ฉันต้องการใช้ไฟล์และ cache ชั่วคราวระหว่าง `RUN` เพื่อให้ build ซ้ำไม่ต้องดาวน์โหลดใหม่และ image ไม่มีไฟล์ส่วนเกิน

Option และค่าเริ่มต้น (`target` ใช้ `dst` หรือ `destination` แทนได้):

| type | option |
|---|---|
| `bind` (ค่าเริ่มต้นเมื่อไม่ระบุ `type`) | `target`; `source` (ราก); `from` = stage หรือ image (build context); `rw`/`readwrite` (อ่านอย่างเดียว) |
| `cache` | `target`; `id` (ค่าของ `target`); `sharing` = `shared`, `private`, `locked` (`shared`); `ro`/`readonly`; `from` (โฟลเดอร์ว่าง); `source` (ราก); `mode` (0755); `uid` (0); `gid` (0) |
| `tmpfs` | `target`; `size` |

- **AC-027-1** Given mount type ใดก็ตามที่ `/m`, When `RUN` เขียนไฟล์ใน `/m` แล้ว build จบ, Then image และขั้นถัดไปไม่มีไฟล์นั้น (อาจเหลือโฟลเดอร์ว่างที่เป็นจุด mount)
- **AC-027-2** Given `type=bind` ไม่มี `from`, When `RUN` อ่านไฟล์ที่ `target`, Then ได้ไฟล์จาก build context ที่ผ่าน `.dockerignore` แล้ว; Given `from=<stage หรือ image>`, Then ได้ไฟล์จากต้นทางนั้น
- **AC-027-3** Given `type=bind` ไม่มี `rw`, When เขียน, Then เขียนไม่ได้; Given มี `rw`, Then เขียนได้ แต่สิ่งที่เขียนหายไปเมื่อ `RUN` จบ และไฟล์ต้นทางบน host ไม่เปลี่ยน
- **AC-027-4** Given `type=cache,target=/c` และ `RUN` เขียนไฟล์ใน `/c`, When build อีกครั้งจน `RUN` นั้นทำใหม่ แม้ใช้ Dockerfile อื่นที่มี `id` เดียวกัน, Then เห็นไฟล์จาก build ก่อน; Given `id` ต่างกัน, Then ไม่เห็น
- **AC-027-5** Given สอง build พร้อมกันที่ใช้ cache `id` เดียวกัน, When ใช้ `shared` / `locked` / `private`, Then ทั้งคู่ใช้ cache เดียวกันพร้อมกัน / ตัวที่สองรอจนตัวแรกปล่อย / ตัวที่สองได้ cache แยก
- **AC-027-6** Given cache ใหม่ที่ระบุ `mode`, `uid`, `gid`, When สร้าง, Then โฟลเดอร์มีค่าตามนั้น; Given ระบุ `from` และ `source`, Then เริ่มด้วยเนื้อหาจากต้นทางนั้น; Given `ro`, Then เขียนไม่ได้
- **AC-027-7** Given `type=tmpfs,size=1m`, When เขียนไฟล์ 2 MB ใน `target`, Then เขียนไม่สำเร็จเพราะเต็ม
- **AC-027-8** Given build แล้ว, When เนื้อหาไฟล์ใน bind mount เปลี่ยน, Then `RUN` ทำใหม่; When เปลี่ยนเฉพาะ mtime, Then ใช้ cache
- **AC-027-9** Given build แล้ว, When เปลี่ยนเฉพาะเนื้อหาใน cache mount หรือล้าง cache mount, Then `RUN` ยังใช้ layer cache; When เปลี่ยน option ของ `--mount`, Then `RUN` ทำใหม่
- **AC-027-10** Given `--no-cache`, When build, Then `RUN` ทำใหม่ แต่เนื้อหาใน cache mount ยังอยู่
- **AC-027-11** Given `RUN` มี `--mount` หลายตัว หรือเป็น exec form หรือ heredoc, When build, Then mount ทุกตัวมีผล
- **AC-027-12** Given `type` หรือ option ที่ไม่มีอยู่ หรือไม่มี `target` ใน type ที่ต้องมี, When build, Then ล้มเหลวก่อนเริ่มขั้นแรกพร้อมเลขบรรทัด
- **AC-027-13** Given build ล้มเหลวหรือถูกกด Ctrl+C ระหว่าง `RUN --mount`, When ตรวจ host, Then ไม่มี mount ค้าง และ build ครั้งต่อไปไม่ติด lock ของ cache

#### REQ-028 secret และ SSH ระหว่าง build (must)

ในฐานะนักพัฒนา ฉันต้องการใช้ token และ SSH key ตอน build เพื่อดึงของส่วนตัวโดยไม่ให้ความลับติดไปใน image

Flag ของ `rocker build` (ใช้ซ้ำได้):

- `--secret [type=file,]id=<id>[,src=<path>]` หรือ `--secret [type=env,]id=<id>[,env=<ตัวแปร>]` ถ้าไม่ระบุ `type` ให้เลือก `env` เมื่อมีตัวแปรชื่อตรงกับ `id` นอกนั้นเป็น `file` ส่วน `src` และ `env` ใช้ค่า `id` เมื่อไม่ระบุ
- `--ssh default|<id>[=<socket>]` ผ่าน SSH agent เท่านั้น การระบุไฟล์ key ไว้หลัง v1 (Q16)

| type | option และค่าเริ่มต้น |
|---|---|
| `secret` | `id` (ชื่อไฟล์ของ `target`); `target` (`/run/secrets/<id>` เมื่อไม่ระบุทั้ง `target` และ `env`); `env`; `required` (`false`); `mode` (0400); `uid` (0); `gid` (0) |
| `ssh` | `id` (`default`); `target` (`/run/buildkit/ssh_agent.${N}`); `required` (`false`); `mode` (0600); `uid` (0); `gid` (0) |

- **AC-028-1** Given `--secret id=tok,src=tok.txt` และ `RUN --mount=type=secret,id=tok`, When `RUN` อ่าน `/run/secrets/tok`, Then ได้เนื้อหาของ `tok.txt` และไฟล์มี mode 0400 เจ้าของ 0:0
- **AC-028-2** Given `--secret id=API_KEY` และมีตัวแปรชื่อเดียวกันบน host, When `RUN` ใช้ secret ด้วย `env=API_KEY`, Then เห็นเป็น environment variable; Given ระบุทั้ง `target` และ `env`, Then ได้ทั้งไฟล์และตัวแปร
- **AC-028-3** Given secret ที่มีค่าไม่ซ้ำใคร และ `RUN` ที่อ่านโดยไม่พิมพ์หรือบันทึกค่า, When build สำเร็จ ล้มเหลว หรือถูกกด Ctrl+C, Then ค้นค่านั้นไม่พบใน image, ผลของ `inspect`, layer cache, output ของ build หรือไฟล์ใดที่ rocker เก็บบน host
- **AC-028-4** Given ขั้นถัดไปที่ไม่ได้ mount secret, When อ่าน path หรือตัวแปรเดิม, Then ไม่มีค่า
- **AC-028-5** Given build แล้ว, When เปลี่ยนเฉพาะค่าของ secret, Then `RUN` ใช้ cache; When เปลี่ยน `id` หรือ `target`, Then `RUN` ทำใหม่
- **AC-028-6** Given ไม่ได้ส่ง secret หรือ SSH ที่ `RUN` อ้าง, When `required=true`, Then ล้มเหลวพร้อมเลขบรรทัดและ `id`; When ไม่ระบุ `required`, Then `RUN` ทำงานโดยไม่มี mount นั้น
- **AC-028-7** Given `--secret` ที่ชี้ไฟล์หรือตัวแปรที่ไม่มีอยู่, When build, Then ล้มเหลวก่อนเริ่มขั้นแรก ข้อความระบุ `id` แต่ไม่แสดงค่า
- **AC-028-8** Given SSH agent บน host มี key และใช้ `--ssh default`, When `RUN --mount=type=ssh ssh-add -l`, Then เห็น key เดียวกับ agent และ private key ไม่อยู่ใน image หรือไฟล์ใน container
- **AC-028-9** (ยกเลิก 2026-12-30 ตาม Q16 แทนด้วย AC-028-11)
- **AC-028-10** Given `--ssh default` แต่ไม่พบ `SSH_AUTH_SOCK`, When build, Then ล้มเหลวและข้อความบอกชื่อตัวแปร พร้อมเตือนว่า `sudo` อาจไม่ส่งตัวแปรต่อ
- **AC-028-11** Given `--ssh <id>=<path>` ที่ path ไม่ใช่ socket เช่นไฟล์ key, When build, Then ล้มเหลวก่อนเริ่มขั้นแรก ข้อความบอกว่ายังไม่รองรับไฟล์ key และแนะนำ `ssh-add`

rocker ไม่ปิดบังค่าที่คำสั่งใน `RUN` พิมพ์หรือเขียนลงไฟล์นอก mount เอง ต้องระบุข้อนี้ในคู่มือ

#### REQ-029 ล้าง build cache (must)

ในฐานะนักพัฒนา ฉันต้องการล้าง cache ของ build เพื่อคืนพื้นที่หรือเริ่มใหม่เมื่อ cache เสีย

- **AC-029-1** Given มี layer cache และ cache mount ที่ไม่ได้ใช้อยู่, When `rocker builder prune -a -f`, Then ทั้งสองถูกลบ, แสดงพื้นที่ที่คืนได้ และ image ที่มี tag ยังรันได้
- **AC-029-2** Given มีทั้งสองแบบ, When `rocker builder prune -f --filter type=exec.cachemount`, Then ลบเฉพาะ cache mount และ build ซ้ำยังใช้ layer cache
- **AC-029-3** Given ไม่ใช้ `-f`, When `rocker builder prune`, Then ถามยืนยันก่อน และไม่ลบถ้าไม่ยืนยัน
- **AC-029-4** Given build กำลังใช้ cache อยู่, When `prune`, Then build นั้นทำงานต่อจนสำเร็จ

### M3: รันเบื้องหลังและดูแล

#### REQ-012 วงจรชีวิต container (must)

ในฐานะนักพัฒนา ฉันต้องการรัน หยุด และเริ่ม container ใหม่ เพื่อใช้กับบริการที่รันต่อเนื่อง

- **AC-012-1** Given image, When `rocker run -d --name web <image>`, Then แสดง container ID, คืน prompt และ `web` ยังรันอยู่หลังปิด terminal นั้น
- **AC-012-2** Given container ที่จัดการ SIGTERM, When `rocker stop`, Then process ได้ SIGTERM (หรือ signal จาก `STOPSIGNAL`) และจบด้วย exit code ของตัวเอง
- **AC-012-3** Given container ที่ไม่สนใจ SIGTERM, When `rocker stop`, Then ถูกบังคับหยุดหลัง 10 วินาที (คลาดเคลื่อนไม่เกิน 2 วินาที) และ exit code เป็น 137; When ใช้ `-t 2`, Then ใช้ 2 วินาทีแทน
- **AC-012-4** Given container ที่หยุดแล้วและเคยเขียนไฟล์ไว้, When `rocker start`, Then รันด้วยคำสั่งและ option เดิม และไฟล์ยังอยู่
- **AC-012-5** Given container หยุดอยู่แล้ว / รันอยู่แล้ว, When `stop` / `start`, Then exit 0 และสถานะไม่เปลี่ยน
- **AC-012-6** Given ชื่อที่ถูกใช้แล้ว, When `run --name` ชื่อนั้น, Then ล้มเหลวและ container เดิมไม่ถูกกระทบ

#### REQ-013 ดู log (must)

ในฐานะนักพัฒนา ฉันต้องการดู output ของ container เบื้องหลัง เพื่อหาสาเหตุเมื่อมีปัญหา

- **AC-013-1** Given container เขียนทั้ง stdout และ stderr, When `rocker logs`, Then ได้ครบ โดยออกทาง stdout และ stderr ตามต้นทาง
- **AC-013-2** Given container จบแล้วแต่ยังไม่ถูกลบ, When `logs`, Then ยังดูได้
- **AC-013-3** Given container รันอยู่, When `logs -f`, Then แสดงบรรทัดใหม่ภายใน 1 วินาที และคำสั่งจบเมื่อ container จบ
- **AC-013-4** Given container ไม่มี output, When `logs`, Then exit 0 และไม่แสดงอะไร

#### REQ-014 รันคำสั่งใน container ที่ทำงานอยู่ (must)

ในฐานะนักพัฒนา ฉันต้องการเข้าไปใน container ที่รันอยู่ เพื่อตรวจสอบปัญหา

- **AC-014-1** Given container รันอยู่, When `rocker exec web ps`, Then เห็น process ชุดเดียวกับที่ container เห็น
- **AC-014-2** Given container รันอยู่, When `rocker exec -it web sh` แล้วออก, Then โต้ตอบได้และ container ยังรันต่อ
- **AC-014-3** Given คำสั่งที่จบด้วยรหัส 4, When `exec`, Then rocker จบด้วยรหัส 4
- **AC-014-4** Given container ที่หยุดแล้ว, When `exec`, Then ล้มเหลวและข้อความบอกว่าไม่ได้รันอยู่
- **AC-014-5** Given image กำหนด `USER`, `ENV`, `WORKDIR`, When `exec` ไม่มี option, Then ใช้ค่าเดียวกับ container

#### REQ-023 `HEALTHCHECK` (must)

ในฐานะนักพัฒนา ฉันต้องการเห็นว่าบริการใน container ใช้งานได้จริง เพื่อแยกออกจากกรณีที่ process ยังอยู่แต่บริการเสีย

Option: `--interval` (30s), `--timeout` (30s), `--start-period` (0s), `--start-interval` (5s), `--retries` (3) ค่าในวงเล็บคือค่าเริ่มต้นตาม Docker

- **AC-023-1** Given image ที่มี `HEALTHCHECK --interval=2s CMD true`, When `run -d` แล้วปิด terminal, Then `rocker ps` แสดง `starting` ก่อน และแสดง `healthy` ภายใน 5 วินาที
- **AC-023-2** Given `--interval=2s --retries=3` และคำสั่งตรวจที่จบด้วยรหัส 1, When ล้มเหลวติดกัน 3 ครั้ง, Then `ps` แสดง `unhealthy` และ container ยังรันต่อ; When คำสั่งตรวจกลับมาสำเร็จ, Then แสดง `healthy`
- **AC-023-3** Given `--timeout=1s` และคำสั่งตรวจที่ใช้ 10 วินาที, When ถึงรอบตรวจ, Then นับเป็นล้มเหลวและ process ของคำสั่งตรวจไม่ค้างใน container
- **AC-023-4** Given `--start-period=10s --interval=2s --start-interval=1s --retries=1` และคำสั่งตรวจล้มเหลวเสมอ, When ยังไม่ครบ 10 วินาที, Then สถานะเป็น `starting`; When ผ่านไป 15 วินาที, Then เป็น `unhealthy`
- **AC-023-5** Given base มี `HEALTHCHECK` และ image ลูกมี `HEALTHCHECK NONE`, When run ลูก, Then ไม่มีการตรวจและ `ps` ไม่แสดงสถานะสุขภาพ
- **AC-023-6** Given คำสั่งตรวจมี output, When `rocker inspect <container>`, Then เห็นสถานะ, exit code และ output 4096 byte แรกของการตรวจล่าสุด
- **AC-023-7** Given container ที่มีการตรวจ, When `stop` หรือ `rm -f`, Then ไม่มี process ที่เกี่ยวกับการตรวจเหลือบน host; When `start` อีกครั้งหลัง `stop`, Then สถานะเริ่มจาก `starting`
- **AC-023-8** Given image ที่ build ด้วย rocker ใน M2 หรือ pull มาซึ่งมี `HEALTHCHECK`, When run โดยไม่ build ใหม่, Then การตรวจทำงาน

### M4: ใช้กับงาน dev จริง

#### REQ-015 เปิด port (must)

ในฐานะนักพัฒนา ฉันต้องการเรียกบริการใน container จาก host และเครื่องอื่นใน LAN เพื่อทดสอบแอป

รูปแบบ: `-p [IP:]hostPort:containerPort[/tcp]` ใช้ซ้ำได้หลายครั้ง ถ้าไม่ระบุ IP ให้เปิดทุก interface (IPv4) เหมือน Docker

- **AC-015-1** Given image อ้างอิง, When `rocker run -d -p 8080:8080 rocker-hello:1` แล้ว `curl http://localhost:8080/` จาก host, Then ได้ `hello rocker`
- **AC-015-2** Given host เป็น WSL2 ที่ใช้การตั้งค่า network เริ่มต้น, When เปิด `http://localhost:8080/` จาก Windows, Then ได้ผลเดียวกัน
- **AC-015-3** Given ใช้ `-p 127.0.0.1:8080:8080`, When เรียกผ่าน IP อื่นของ host, Then เชื่อมต่อไม่ได้
- **AC-015-4** Given host port ถูกใช้อยู่, When run, Then ล้มเหลว ข้อความระบุ port และไม่มี container ค้างในสถานะกำลังรัน
- **AC-015-5** Given container หยุดหรือถูกลบ, When เปิด container ใหม่ด้วย host port เดิม, Then สำเร็จ
- **AC-015-6** Given image มี `EXPOSE` แต่ไม่ใช้ `-p`, When run, Then host ไม่มี port ใหม่เปิด
- **AC-015-7** Given host เป็น Linux จริงที่ firewall อนุญาต port 8080 และใช้ `-p 8080:8080`, When เครื่องอื่นใน LAN เปิด `http://<IP ของ host ใน LAN>:8080/`, Then ได้ `hello rocker`
- **AC-015-8** Given WSL2 โหมด NAT (ค่าเริ่มต้น) ที่ตั้ง portproxy และ firewall ตามคู่มือ และใช้ `-p 8080:8080`, When เครื่องอื่นใน LAN เปิด `http://<IP ของ Windows ใน LAN>:8080/`, Then ได้ `hello rocker`
- **AC-015-9** Given WSL2 โหมด mirrored ที่ตั้ง firewall ตามคู่มือ และใช้ `-p 8080:8080`, When เครื่องอื่นใน LAN เปิด `http://<IP ของ Windows ใน LAN>:8080/`, Then ได้ `hello rocker`
- **AC-015-10** Given WSL2 โหมด mirrored, When เปิด `http://localhost:8080/` จาก Windows, Then ได้ `hello rocker`
- **AC-015-11** Given ใช้ `-p 127.0.0.1:8080:8080` และ host ตั้งค่าแบบ AC-015-7, AC-015-8 หรือ AC-015-9, When เครื่องอื่นใน LAN เรียก port 8080, Then เชื่อมต่อไม่ได้ แต่ `curl http://localhost:8080/` จาก host ยังได้ `hello rocker`
- **AC-015-12** Given WSL2, When `run -p`, `stop` และ `rm`, Then `.wslconfig`, รายการ portproxy และกฎ firewall ของ Windows เหมือนก่อนรัน
- **AC-015-13** Given คู่มือ LAN บน WSL2, When ทำตามบนเครื่องที่ใช้ค่าเริ่มต้น, Then AC-015-8 หรือ AC-015-9 ผ่านตามโหมดที่เลือก และคู่มือมีครบตามรายการด้านล่าง

คู่มือ LAN บน WSL2 ต้องมี:

- วิธีตั้งและวิธีย้อนกลับของทั้งสองโหมด: mirrored (Windows 11 22H2 ขึ้นไป) กับ Hyper-V firewall และ NAT กับ `netsh interface portproxy` และ Windows firewall โดยเปิดเฉพาะ port ที่ใช้
- โหมด NAT: IP ของ WSL2 เปลี่ยนได้หลัง restart จึงต้องตั้ง portproxy ใหม่ และห้ามใช้ `connectaddress=127.0.0.1` เพราะจะเปิด port ที่ตั้งใจให้เข้าได้เฉพาะเครื่องออกสู่ LAN
- โหมด mirrored: Microsoft ระบุปัญหาที่ทราบว่า Docker Desktop สร้าง container ที่ใช้ `-p` ไม่สำเร็จ พร้อมทางเลี่ยง และ TCP port 135, 1900, 2869, 3702, 5004, 5357, 5358 ส่งเข้า WSL2 ไม่ได้
- การเปลี่ยนโหมดมีผลกับทุก distro และต้อง `wsl --shutdown`
- คำเตือนว่า `-p` ที่ไม่ระบุ IP เปิดให้ LAN เข้าถึง และวิธีจำกัดด้วย `127.0.0.1`

อ้างอิง: [WSL networking](https://learn.microsoft.com/en-us/windows/wsl/networking), [WSL settings](https://learn.microsoft.com/en-us/windows/wsl/wsl-config), [WSL troubleshooting](https://learn.microsoft.com/en-us/windows/wsl/troubleshooting)

#### REQ-016 bind mount (must)

ในฐานะนักพัฒนา ฉันต้องการใช้โฟลเดอร์บน host ใน container เพื่อแก้โค้ดโดยไม่ต้อง build ใหม่

- **AC-016-1** Given โฟลเดอร์บน host, When `-v /host/dir:/data`, Then การแก้ไฟล์จากฝั่งหนึ่งเห็นได้จากอีกฝั่ง
- **AC-016-2** Given ใช้ `:ro`, When container เขียนไฟล์, Then เขียนไม่ได้และไฟล์บน host ไม่เปลี่ยน
- **AC-016-3** Given ปลายทางมีไฟล์อยู่ใน image, When mount ทับ, Then เห็นเฉพาะเนื้อหาจาก host และ image ไม่เปลี่ยน
- **AC-016-4** Given host path ไม่มีอยู่, When run, Then สร้างเป็นโฟลเดอร์ว่างแล้วรัน (ตาม `-v` ของ Docker)
- **AC-016-5** Given container ถูกลบด้วย `rm -f`, When ดูโฟลเดอร์บน host, Then ไฟล์ยังอยู่ครบ

#### REQ-017 จำกัดทรัพยากร (should)

ในฐานะนักพัฒนา ฉันต้องการจำกัดทรัพยากรของ container เพื่อไม่ให้ container หนึ่งทำให้เครื่องค้าง

- **AC-017-1** Given `--memory 64m`, When process ใช้ memory เกินจนถูก kernel หยุด, Then container จบด้วย 137 และ host กับ container อื่นยังทำงาน
- **AC-017-2** Given `--cpus 0.5` และงานที่ใช้ CPU เต็มนาน 10 วินาที, When วัด CPU time ของ container, Then อยู่ระหว่าง 4 ถึง 6 วินาที
- **AC-017-3** Given `--pids-limit 20`, When container พยายามสร้าง 50 process พร้อมกัน, Then มีไม่เกิน 20 process
- **AC-017-4** Given ค่าผิด เช่น `--memory abc` หรือ `--cpus -1`, When run, Then exit 125 และไม่สร้าง container
- **AC-017-5** Given ไม่ระบุ option เหล่านี้, When run, Then rocker ไม่ตั้งเพดานให้

#### REQ-024 `VOLUME` (must)

ในฐานะนักพัฒนา ฉันต้องการให้ path ที่ประกาศด้วย `VOLUME` เก็บข้อมูลแยกจาก container เพื่อให้ image เช่นฐานข้อมูลทำงานเหมือนบน Docker

- **AC-024-1** Given image มี `VOLUME /data`, When run สอง container, Then `rocker volume ls` มี anonymous volume ใหม่สองรายการ และแต่ละ container ไม่เห็นข้อมูลของกัน
- **AC-024-2** Given image มีไฟล์ใน `/data`, When run, Then ไฟล์ปรากฏใน volume พร้อมเจ้าของและ mode เดิม
- **AC-024-3** Given container เขียนข้อมูลใน `/data`, When `stop` แล้ว `start`, Then ข้อมูลยังอยู่
- **AC-024-4** Given anonymous volume, When container จบด้วย `run --rm` หรือถูกลบด้วย `rm -v`, Then volume ถูกลบ; When ใช้ `rm` ไม่มี `-v`, Then volume ยังอยู่และลบได้ด้วย `rocker volume rm`
- **AC-024-5** Given image มี `VOLUME /data`, When run ด้วย `-v /host/dir:/data`, Then ใช้โฟลเดอร์ของ host และไม่สร้าง anonymous volume
- **AC-024-6** Given anonymous volume ที่มี container ใช้อยู่, When `rocker volume rm`, Then ล้มเหลวและข้อมูลยังอยู่
- **AC-024-7** Given image ที่ build ด้วย rocker ก่อน M4 หรือ pull มาซึ่งมี `VOLUME`, When run โดยไม่ build ใหม่, Then ได้ผลตาม AC-024-1

#### REQ-020 named volume (should)

ย้ายจาก M5 (could) เพราะ REQ-024 ต้องมีการเก็บ แสดง และลบ volume อยู่แล้ว

ในฐานะนักพัฒนา ฉันต้องการเก็บข้อมูลที่อยู่ต่อหลังลบ container เพื่อใช้กับฐานข้อมูลหรือข้อมูลทดสอบ

- **AC-020-1** Given `-v data:/var/lib/app`, When ลบ container แล้วสร้างใหม่ด้วย volume เดิม, Then ข้อมูลยังอยู่
- **AC-020-2** Given volume ว่างและปลายทางใน image มีไฟล์, When run ครั้งแรก, Then ไฟล์ถูกคัดลอกเข้า volume
- **AC-020-3** Given มี volume, When `rocker volume ls` และ `rocker volume rm`, Then แสดงและลบได้
- **AC-020-4** Given volume ที่มี container ใช้อยู่, When `volume rm`, Then ล้มเหลวและข้อมูลยังอยู่

ก่อนทำ REQ-020 การใช้ `-v` ที่ต้นทางไม่ใช่ path ให้ล้มเหลวพร้อมข้อความว่ายังไม่รองรับ named volume

## กฎและกรณีพิเศษ

- อ้าง container ได้ด้วยชื่อ, ID เต็ม หรือส่วนต้นของ ID ที่ไม่กำกวม หากกำกวมให้ล้มเหลว
- ถ้าไม่ระบุ `--name` ให้ตั้งชื่อที่ไม่ซ้ำให้
- build หรือ tag ด้วยชื่อที่มีอยู่แล้ว ย้ายชื่อไป image ใหม่ โดยไม่ลบ image เดิม
- `--build-arg` ที่ Dockerfile ไม่ได้ประกาศ ให้เตือนแล้วทำต่อ
- ดิสก์เต็มระหว่าง pull หรือ build ให้ล้มเหลวพร้อมบอกสาเหตุ และ image เดิมยังใช้ได้
- layer จาก registry ที่มี path ชี้ออกนอก image ต้องไม่เขียนไฟล์ลง host
- log ของ v1 ไม่มีการจำกัดขนาดหรือหมุนไฟล์ ต้องระบุข้อจำกัดนี้ในคู่มือ

## Non-functional requirement

- เขียนด้วย Rust (ผู้ใช้ระบุ)
- ข้อจำกัดของ host เป็นไปตาม A1, A3 และ A7
- ความเสถียรและการเก็บกวาดวัดด้วย REQ-005
- ยังไม่มีเกณฑ์ความเร็วหรือขนาด เพราะผู้ใช้ไม่ได้ระบุ

## การตัดสินใจ

Q1-Q11 ใช้ค่าที่แนะนำทุกข้อ ยกเว้น Q8 (2026-12-30)

- **ผู้ใช้เห็นชอบแล้ว**: Q1-Q6, Q9-Q16
- **Q8**: ผู้ใช้ให้รองรับ multi-stage build ตามมาตรฐาน Dockerfile (2026-12-30) จึงย้าย REQ-019 เป็น must ใน M2
- **ทุกคำสั่งของ Dockerfile**: ผู้ใช้สั่ง "เพิ่มชุดที่แนะนำเข้า M2 ได้เลย โดยให้รองรับทุกคำสั่งของ Dockerfile" (2026-12-30) ชุดที่แนะนำคือ `ADD` (ไฟล์ในเครื่องและแตก tar), `SHELL`, `MAINTAINER` และ `COPY --chmod` จึงเพิ่ม REQ-021 ถึง REQ-024 และเปลี่ยน `STOPSIGNAL` เป็น must
- **heredoc และ `RUN --mount`**: ผู้ใช้สั่ง "เพิ่ม heredoc กับ RUN --mount เข้า M2 ด้วย" (2026-12-30) จึงเพิ่ม REQ-026 ถึง REQ-028
- **รอบล่าสุด**: ผู้ใช้ตอบ "ตามที่แนะนำ และให้เครื่องอื่นใน LAN เรียกได้ด้วย" (2026-12-30) จึงตัดสินเรื่องต่อไปนี้
  - M1: ย้าย REQ-018 มาเป็น must, สัญญาณครั้งที่ 3 บังคับหยุด (AC-002-12), kernel ขั้นต่ำ 6.8 (AC-004-5) และรับทราบข้อจำกัดเมื่อปิด terminal (AC-002-13)
  - M2: แบ่งเป็น M2a-M2d และใช้ค่าที่แนะนำของ Q12-Q16
  - M3-M4: `HEALTHCHECK` อยู่ใน M3, `VOLUME` และ named volume อยู่ใน M4, ยุบ M5, ใช้ค่าที่แนะนำของ Q11 และให้ LAN เรียก port ได้ (AC-015-7 ถึง AC-015-13)
- **ยังเป็นสมมติฐาน เพราะยังไม่ได้ถามผู้ใช้โดยตรง**: Q7 (เฉพาะ `linux/amd64`), `ADD` จาก HTTP(S) URL, `inspect` (REQ-025) เพื่อตรวจ metadata และ `builder prune` (REQ-029) เพื่อล้าง cache mount

| รหัส | คำถาม | ค่าที่แนะนำ | ผลถ้าเปลี่ยน |
|---|---|---|---|
| Q1 | รันบน Linux เท่านั้น และให้ Windows ใช้ผ่าน WSL2 ใช่หรือไม่ | ใช่ | ถ้าต้องรันบน Windows โดยตรง ขอบเขตเปลี่ยนเกือบทั้งหมด |
| Q2 | ให้เขียน runtime เองใน Rust หรือใช้ `runc` ได้ | เขียนเอง | ใช้ `runc` จะลดงาน M1 และ M3 แต่ได้เรียนรู้น้อยลง |
| Q3 | v1 ใช้สิทธิ์ root ได้หรือไม่ | ได้ ทำ rootless ภายหลัง | rootless กระทบ storage, network และ limit จึงเพิ่มงานเกือบทุก milestone |
| Q4 | ไม่มี daemon ใช่หรือไม่ | ใช่ | ถ้ามี daemon ต้องเพิ่ม requirement เรื่อง service, API และสิทธิ์ |
| Q5 | เป้าหมายคือเรียนรู้/ใช้ส่วนตัว หรือใช้งาน production | เรียนรู้/ใช้ส่วนตัว | production ต้องเพิ่มเรื่องความปลอดภัยนอกเหนือจาก REQ-018 |
| Q6 | คำสั่งและ flag ต้องเหมือน Docker หรือไม่ | เหมือน เฉพาะส่วนที่รองรับ | ถ้าออกแบบใหม่ `ui` ต้องกำหนดคำสั่งทั้งหมดก่อนเริ่ม M1 |
| Q7 | รองรับเฉพาะ `linux/amd64` พอหรือไม่ | พอ | เพิ่ม arm64 ต้องมีเครื่องทดสอบ |
| Q8 | multi-stage build ต้องอยู่ใน v1 หรือไม่ มี Dockerfile จริงที่อยากใช้กับ v1 หรือไม่ | อยู่ใน M5 (ผู้ใช้เลือกให้อยู่ใน M2) | REQ-019 เป็น must ใน M2 |
| Q9 | เมื่อเจอคำสั่งที่ไม่รองรับ (ปัจจุบันเหลือเฉพาะ flag และไวยากรณ์) ให้หยุดหรือเตือนแล้วข้าม | หยุด | การข้ามทำให้ build ผ่านมากขึ้น แต่ image อาจผิด |
| Q10 | ต้อง `push` หรือ login ใช้ registry ส่วนตัวใน v1 หรือไม่ | ไม่ | เพิ่มงานเรื่องการยืนยันตัวตนและการเก็บรหัส |
| Q11 | `-p` ที่ไม่ระบุ IP ให้เปิดทุก interface เหมือน Docker หรือเฉพาะ `127.0.0.1` | เหมือน Docker | แบบ `127.0.0.1` ปลอดภัยกว่า แต่เครื่องอื่นเรียกไม่ได้ |
| Q12 | ให้รองรับ `FROM --platform` หรือไม่ | เพิ่มใน M2b เฉพาะค่าที่ได้ผลเป็น `linux/amd64` ค่าอื่นให้ล้มเหลว | ถ้าไม่เพิ่ม Dockerfile ที่ใช้ `--platform=$BUILDPLATFORM` จะ build ไม่ได้ |
| Q13 | ให้รองรับ flag ของ `ADD`, `ADD` จาก Git และ URL ที่ต้องยืนยันตัวตนหรือไม่ | เพิ่ม `--chown` และ `--chmod` ใน M2c ที่เหลือไว้หลัง v1 | สอง flag นี้ใช้กติกาเดียวกับ `COPY` ส่วน Git เพิ่มงานดึง repository |
| Q14 | ให้รองรับ `RUN --network` และ `--security` หรือไม่ | ไว้หลัง v1 | Dockerfile ที่ใช้จะ build ไม่ได้จนกว่าจะเพิ่ม |
| Q15 | ให้รองรับ `COPY --link`, `--parents`, `--exclude`, `--build-context` และ `# escape=` หรือไม่ | ไว้หลัง v1 | Dockerfile ที่ใช้จะ build ไม่ได้จนกว่าจะเพิ่ม |
| Q16 | เลื่อน `--ssh <id>=<key>` แบบไฟล์ key (AC-028-9) ไปหลัง v1 ได้หรือไม่ | เลื่อน โดยคง `--ssh` ผ่าน SSH agent ไว้ | การรับไฟล์ key ทำให้ rocker ต้องให้บริการ SSH agent เอง ผู้ใช้เลี่ยงได้ด้วย `ssh-add` |
