# ADR-0002: ใช้ overlayfs กับ layer ที่แตกแล้วและอ้างด้วย diffID

สถานะ: อนุมัติแล้ว
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: REQ-001, REQ-002, REQ-003, REQ-005, REQ-009, REQ-019, [overlayfs](https://docs.kernel.org/filesystems/overlayfs.html), [OCI layer spec](https://github.com/opencontainers/image-spec/blob/main/layer.md)

## บริบท

ต้องแชร์ layer ระหว่าง image (AC-003-6), แยกการเขียนของแต่ละ container (AC-002-4) และให้ M2 เก็บผลแต่ละขั้นเป็น layer ได้ รูปแบบบนดิสก์เปลี่ยนภายหลังยากเพราะต้องย้ายข้อมูลผู้ใช้

## ทางเลือก

1. **overlayfs ของ kernel** บน ext4
2. คัดลอก rootfs เต็มทุก container: ง่าย แต่ช้าและเปลืองดิสก์ และ M2 ต้องเทียบไฟล์เองเพื่อหา diff
3. btrfs/zfs snapshot หรือ fuse-overlayfs: ต้องมี filesystem หรือโปรแกรมเพิ่ม

คีย์ของ layer: **diffID** (SHA-256 ของ tar ที่คลายแล้ว) เทียบกับ chainID (ผูกกับลำดับ layer ข้างใต้)

## สิ่งที่เลือก

- ทางเลือก 1 โดย layer อยู่ที่ `layers/<diffID>/diff` ในรูปที่ overlayfs อ่านได้ทันที (whiteout เป็น char device 0/0, opaque เป็น xattr)
- ใช้ diffID เพราะการแตก layer ของเราไม่ขึ้นกับ layer ข้างใต้ จึงแชร์ได้มากกว่าและไม่ต้องเก็บ parent
- ไม่เก็บ blob ที่บีบอัดหลังแตกเสร็จ เพราะ v1 ไม่มี `push`
- image มีรายการของตัวเอง แยกจากชื่อ image ที่ไม่มี tag จึงอยู่ได้
- เก็บ image config เป็น bytes เดิมทุกตัว field ที่ยังไม่ใช้จึงไม่หาย และ digest คงเดิม
- mount overlay **ใน mount namespace ของ container เท่านั้น** ไม่มี mount บน host ให้เก็บกวาด
- mount ด้วย `fsopen`/`fsconfig` และ `lowerdir+` ทีละชั้น เพื่อไม่ติดเพดานหนึ่ง page ของ option ใน `mount(2)`
- ตั้ง `redirect_dir=nofollow,index=off,metacopy=off` เอง ไม่พึ่งค่า default ของ kernel

## ผลที่ตามมา

- ต้องใช้ kernel 6.8 ขึ้นไป (`lowerdir+`, AC-004-5) เครื่องที่ใช้อยู่เป็น 6.18
- ข้อมูลต้องอยู่บน filesystem ของ Linux ที่รองรับ xattr และ device node ใช้ `/mnt/d` (9p) ไม่ได้
- สร้าง tar เดิมกลับมาแบบ byte ต่อ byte ไม่ได้ ถ้าภายหลังทำ `push` ต้อง pull ใหม่หรือเริ่มเก็บ blob
- tar ที่ไม่มีรายการของโฟลเดอร์แม่ จะได้โฟลเดอร์แม่เป็น `0755 root:root` ซึ่งทับ metadata ของ layer ล่าง เป็นข้อจำกัดที่ยอมรับ
- ตรวจแล้วว่าไม่ปิดทาง M2: รายละเอียดอยู่ใน [design M1](../design/rocker-m1.md#ตรวจว่าไม่ปิดทาง-m2-m4)
