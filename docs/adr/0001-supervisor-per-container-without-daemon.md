# ADR-0001: ใช้ supervisor ต่อ container แทน daemon

สถานะ: อนุมัติแล้ว
อัปเดตล่าสุด: 2026-12-30
อ้างอิง: A4, REQ-002, REQ-005, REQ-012, REQ-013, REQ-014, [design M1](../design/rocker-m1.md)

## บริบท

A4 กำหนดว่าไม่มี daemon แต่ยังต้องมี process หนึ่งรอเก็บ exit code, ส่งต่อ I/O, เก็บกวาด และตั้งแต่ M3 ต้องเขียน log กับรัน `HEALTHCHECK` ตามรอบตลอดอายุ container

## ทางเลือก

1. **CLI เป็น supervisor เองตอน foreground และ re-exec เป็น process แยกตอน `-d`** ใช้โค้ด supervisor ชุดเดียว
2. แยก shim process ทุกครั้งตั้งแต่ M1 แล้วให้ CLI attach ผ่าน socket (แบบ containerd-shim)
3. ไม่มีผู้ดูแล ปล่อย container ให้ init ของ host รับไป

## สิ่งที่เลือก

ทางเลือก 1

- หนึ่ง container ที่รันอยู่มี supervisor หนึ่งตัว เป็น parent ของ PID 1 และเป็นผู้เขียน `state.json` เพียงรายเดียวขณะรัน
- supervisor ถือ `flock` บน `containers/<id>/lock` ตลอดอายุ รวมช่วงเก็บกวาด kernel ปลดล็อกให้เมื่อ process ตายไม่ว่าด้วยเหตุใด จึงใช้การถือล็อกเป็นหลักฐานว่ายังมีผู้ดูแล แทน PID ที่ถูกใช้ซ้ำได้
- M1 เรียก supervisor ภายใน process ของ `rocker run`
- supervisor รับ input จาก `config.json` และช่อง I/O ที่ผู้เรียกส่งให้ ไม่อ่านสถานะจาก CLI นี่คือเงื่อนไขที่ทำให้ M3 ย้ายไป process แยกได้

ทางเลือก 2 เพิ่ม protocol สำหรับ attach, resize และ signal ที่ M1 ยังไม่ใช้ ทางเลือก 3 เก็บ exit code ไม่ได้ (AC-003-2)

## ผลที่ตามมา

- ปิด terminal (AC-002-13) หรือ `kill -9` ตัว `rocker run` แบบ foreground แล้ว container หยุดตาม **ต่างจาก Docker** ที่ container อยู่ต่อเพราะ daemon ดูแล
- ถ้า supervisor ตายผิดปกติ จะไม่มีใครเก็บกวาดทันที คำสั่ง `rocker` ถัดไปเป็นผู้กู้สถานะ และ exit code จริงหายไป (บันทึก 255)
- ทางไปต่อ (ยังไม่สร้างใน M1):

| ความสามารถ | วิธีต่อยอด |
|---|---|
| `run -d`, `start` | re-exec `rocker` เป็น supervisor ใน session ใหม่ แล้วรอผลการ start ก่อนคืน prompt |
| `logs` | ผู้รับ output ของ supervisor เขียนลงไฟล์เพิ่ม |
| `stop` | process อื่นส่ง signal ถึง PID 1; supervisor บันทึกผล |
| `exec` | process ใหม่ `setns` เข้า namespace และ cgroup ของ container ไม่ต้องคุยกับ supervisor |
| `HEALTHCHECK` | supervisor ตั้งเวลาเอง ใช้กลไกเดียวกับ `exec` และเขียนผลลง `state.json` จึงไม่ต้องมี daemon และไม่มีผู้เขียนซ้อน |
| `-p` | ทรัพยากร network ผูกกับอายุ supervisor |

- ความเสี่ยงของ M3 ที่ยังไม่พิสูจน์: WSL2 อาจปิด distro ที่ไม่มี session เปิดอยู่ แม้ supervisor ยังรัน ต้องทดลองก่อนออกแบบ M3
