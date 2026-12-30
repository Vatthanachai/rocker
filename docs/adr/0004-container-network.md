# ADR-0004: network ของ container

สถานะ: ร่าง
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: REQ-011, REQ-015 (M4), A2, A4, [design M2a](../design/rocker-m2a.md)

รอผู้ใช้เลือก ยังไม่มีโค้ดส่วนนี้

## บริบท

M1 ให้ container มี network namespace ที่มีเพียง `lo` REQ-011 ต้องให้ออกอินเทอร์เน็ตได้ และ M4 ต้องเปิด port ให้ host, Windows และ LAN โดย rocker ไม่มี daemon คอยดูแลค่าที่ตั้งไว้บน host

ตรวจแบบอ่านอย่างเดียวเมื่อ 2026-12-30

| เรื่อง | kali-linux | Ubuntu-24.04 |
|---|---|---|
| `nft` | `/usr/sbin/nft` | ไม่มี |
| `iptables` | `/usr/sbin/iptables` (มีทั้งแบบ nft และ legacy) | ไม่มี |
| `ip` | มี | มี |
| `pasta`, `slirp4netns` | ไม่มี | ไม่มี |

- kernel 6.18 มี `nf_tables`, NAT, masquerade และ `veth` ในตัว ส่วน `bridge`, `tun` และ `nft_ct` เป็น module (`bridge` และ `tun` โหลดอยู่แล้ว)
- ทุก distro ใช้ network namespace เดียวกัน (`net:[4026531833]`) ค่าที่ตั้งจากตัวหนึ่งจึงมีผลกับทุกตัว
- `ip_forward=0`, `rp_filter=2`, `bridge-nf-call-iptables=1`
- WSL ใช้โหมด **mirrored** ซึ่งให้ Linux ใช้ port ขาออกเพียงช่วงเดียว (ขณะตรวจคือ 37795-41890) และตั้ง policy routing เอง
- DNS คือ `10.255.255.254` ซึ่งเป็น IP บน `lo` ของ host container ใน namespace อื่นเรียกตรงไม่ได้ถ้าไม่มีทางส่งต่อ
- Docker Desktop ติดตั้งอยู่แต่ปิดอยู่ตอนตรวจ

## ทางเลือก

### ก. เรียก `nft` หรือ `iptables`

สร้าง bridge และ `veth` แล้วทำ NAT ด้วยคำสั่งภายนอก แบบเดียวกับ Docker

### ข. คุย netlink เอง

ผลบน host เหมือน ก. แต่ rocker ส่งข้อความ `rtnetlink` และ `nf_tables` เอง ไม่ต้องติดตั้งอะไร crate `rustables` เป็น GPL-3.0 ส่วน `nftables` 0.7.0 เรียกโปรแกรม `nft` จึงต้องเขียนข้อความ `nf_tables` เอง

### ค. user-mode network ในตัว supervisor

สร้าง TUN ใน namespace ของ container แล้วให้ supervisor อ่าน packet, จบ TCP/UDP ด้วย `smoltcp` 0.14.0 (0BSD) และเปิด socket ธรรมดาบน host แทน host เห็นเป็นโปรแกรมหนึ่งตัวที่ต่ออินเทอร์เน็ต วิธีเดียวกับ `slirp4netns` และ `pasta` ถ้าใช้ `pasta` แทนการเขียนเอง ผู้ใช้ต้องติดตั้ง package `passt` ทุก distro

### ง. ใช้ network ของ host

ไม่สร้าง network namespace

## เปรียบเทียบ

| เรื่อง | ก. `nft`/`iptables` | ข. netlink | ค. user-mode | ง. host |
|---|---|---|---|---|
| เปิด `ip_forward` | ใช่ มีผลทุก distro | ใช่ | ไม่ | ไม่ |
| กฎ NAT และ bridge บน host | มี | มี | ไม่มี | ไม่มี |
| ต้องติดตั้ง package | ใช่ บน Ubuntu | ไม่ | ไม่ | ไม่ |
| supervisor ตายกะทันหัน | `veth` หายพร้อม namespace แต่กฎ port, IP ที่จอง, bridge และ `ip_forward` ค้าง ต้องกู้โดยคำสั่งถัดไป | เหมือน ก. | หายทั้งหมดพร้อม process | ไม่มีอะไรค้าง |
| ชนกันข้าม distro | ชื่อ bridge, ช่วง IP และกฎ อยู่ร่วมกัน แต่ store และล็อกแยกกัน ต้องแยกช่วงต่อ distro | เหมือน ก. | ไม่ชน ทุก container ใช้ IP เดียวกันได้ | port ชน |
| Docker Desktop | อยู่ใน kernel เดียวกัน ช่วง IP และกฎอาจชน โดยเฉพาะ mirrored (ยังไม่ได้ทดสอบ) | เหมือน ก. | เหมือนโปรแกรมทั่วไป ชนเฉพาะ port ที่เปิดซ้ำ | เหมือน ค. |
| WSL mirrored | masquerade ต้องใช้ port ขาออกในช่วงที่ WSL จัดให้ (ยังไม่ได้ทดสอบ) | เหมือน ก. | ใช้ socket ของ host จึงได้ port ถูกช่วงเอง | ใช้ได้ |
| DNS | ต้องส่งต่อไป `10.255.255.254` | เหมือน ก. | supervisor รับ DNS ของ container แล้วถาม resolver ของ host ให้ | ใช้ของ host |
| `-p` ใน M4 | DNAT และต้องมีตัวฟัง port เพิ่ม เพราะ WSL โหมด NAT ส่งต่อ `localhost` จาก Windows โดยดู port ที่มีโปรแกรมฟัง | เหมือน ก. | supervisor ฟัง port เอง port ซ้ำล้มเหลวทันที, `127.0.0.1` จำกัดได้ตรงตัว | เปิดเองโดยไม่ใช้ `-p` ขัดกับ AC-015-6 |
| AC-011-3 | ผ่าน | ผ่าน | ผ่าน | **ไม่ผ่าน** |
| ความเร็ว | สูงสุด | สูงสุด | ต่ำกว่า และใช้ CPU ใน supervisor | สูงสุด |
| ข้อจำกัด | - | - | `ping` ออกนอกต้องทำเพิ่ม, บริการเห็นต้นทางเป็น IP ของ gateway เว้นแต่ทำเพิ่ม | ไม่แยก network |
| งานเขียน | น้อย แต่ต้องรองรับสองเครื่องมือ | มาก และส่วน `nf_tables` ตรวจยาก | มาก ส่วน TCP พึ่ง `smoltcp` | น้อยมาก |

ถ้าเลือก ก. หรือ ข. `ip_forward` ต้องคงเปิดไว้ เพราะไม่มี daemon ที่รู้ว่าใครใช้อยู่ และการปิดคืนอาจทำให้ Docker หรือ distro อื่นเสีย

## คำแนะนำ

เลือก **ค.** เพราะ

1. ไม่แก้ค่าใดของ host จึงไม่กระทบ distro อื่นหรือ Docker Desktop
2. อายุของ network เท่ากับ supervisor ซึ่งเป็นรูปแบบเดิมใน [ADR-0001](0001-supervisor-per-container-without-daemon.md) ไม่ต้องมีการกู้
3. `-p` ใน M4 เป็นการเพิ่มตัวฟัง port ในที่เดียวกัน เงื่อนไขของ firewall และ LAN เหมือนโปรแกรมทั่วไปใน WSL

ข้อเสียหลักคือความเร็วและงานเขียน ถ้าผู้ใช้ให้ความสำคัญกับความเร็วหรืออยากได้แบบเดียวกับ Docker ให้เลือก ข. และยอมรับการเปิด `ip_forward`

สร้าง TUN, ตั้ง IP และ route ใน user namespace บน kali-linux ได้โดยไม่ใช้ root แล้ว จึงทดสอบส่วนใหญ่ได้โดยไม่ใช้ root ส่วนการต่อ `smoltcp` และความเร็วยังไม่ได้ทดลอง

## ผลที่ตามมา (ถ้าเลือก ค.)

- เพิ่ม dependency `smoltcp`
- init สร้าง TUN แล้วส่ง fd ให้ supervisor ทาง socket เดิม ก่อนลดสิทธิ์ container ไม่ได้ `NET_ADMIN`
- container ใช้ `10.0.2.100/24` เหมือนกันทุกตัว และเรียกหากันตรงไม่ได้ ถ้าต้องการให้ผ่าน `-p` (การเรียกด้วยชื่ออยู่นอก v1 แล้ว)
- ปฏิเสธการต่อไป loopback ของ host เพื่อไม่ให้ container เข้าถึงบริการที่ตั้งใจให้ใช้เฉพาะเครื่อง
- ต้อง mount `/etc/resolv.conf` และ `/etc/hosts` โดยไม่ให้ติดไปใน layer
- init ต้องเปิด `lo` ของ container ซึ่งตอนนี้ปิดอยู่
- supervisor ต้องทำงานต่อเนื่องตลอดอายุ container ซึ่งเป็นจริงอยู่แล้ว
