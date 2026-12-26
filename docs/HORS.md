# Hors 1 telemetry (Khors-1, Bauman MSTU)

Hors 1 (Хорс № 1, NORAD 57188) is a 6U cubesat of the Bauman Moscow State Technical University,
built and run by the students and staff of its design bureau KB "ProKIT" [1]. It was launched on
2023-06-27 from Vostochny with Meteor-M 2-3 and carries cosmic ray detectors (GAMVEKI-GM, GAMVEKI-Ch),
an AIS receiver and a plasma thruster [2]. SatNOGS lists 435.300 MHz with 9600 and 38400 bd FSK and no
telemetry decoder [3].

**No description of the format was found** (team pages, SatNOGS DB, the launch thread on libre.space
[4], web searches). Everything below was worked out on one pass: SatHunterSDR's recording of
2026-12-25, 20:08:53 - 20:12 UTC, Budapest area (JN97), 75 frames with a good CRC. This is receive-side
decoding of an unencrypted downlink.

How sure each item is:

- **confirmed**: matches a fact that does not come from the frame itself, or a check over all the data
- **likely**: fits physically and in several blocks, but nothing independent proves it
- **unknown**: the raw value only

## Using it

Select Hors 1 and its 38400 bd transmitter (auto demod on). The decoder panel shows the frames in words
and the last whole telemetry block; "?" marks the likely fields. Status: `geoscan.telemetry`. From a
file of frames: `cargo run --release --example hors_telemetry -- testdata/hors1_frames.txt`.

## Radio layer (`sh_dsp::geoscan::Hors38k4Deframer`)

2-FSK, 38400 bd, about +-10 kHz deviation; k = 7, r = 1/2 convolutional code (CCSDS polynomials
mirrored, no inversion) over the ASM `1ACFFC1D`, 97 data bytes and a CRC-16/ARC (low byte first); data
and CRC are CCSDS-scrambled. Bursts of several frames.

## Frame and CAN messages (`sh_dsp::hors`)

97 bytes: a count (0 - 8), that many 12-byte messages, `AA` filler. A message is a 32-bit little-endian
id and 8 data bytes, which looks like a CAN bus with extended ids passed on to the radio.

| Id bits | Meaning | |
|---|---|---|
| 0-7 | node: 0x11, 0x09, 0x08, 0x32 seen | likely |
| 8-14 | 0x3F with node 0x11, 0x3E with the others | unknown |
| 15-22 | block header: CRC-8; block data: number of valid bytes (9 = closing pair); else a message type | confirmed for blocks |
| 23 | 1 on the data message of a block pair | confirmed |
| 24-27 | sequence counter, the same in both messages of a pair, +1 per pair, runs on into the node's next block | confirmed |
| 28-31 | 0 | unknown |

## Block transfer

Blocks go out as pairs of messages. The frames of a block may arrive in any order.

| | Header message | Data message |
|---|---|---|
| Chunk | block name (4 bytes), u32 offset 0, 8, 16 ... | up to 8 bytes |
| Closing pair | block name, u32 CRC-32 of the block | u32 0, u32 block length |

- **CRC-8** (header id): poly 0x31, init 0xFF, MSB first, over the header's 8 bytes, the data message's
  8 bytes and its length field. Confirmed: 88 of 88 pairs.
- **CRC-32**: the common one (IEEE 802.3 / zip) over the block. Confirmed: all 5 complete blocks.
- Block names: `72 2F 54 72` (node 0x11, 105 bytes, every ~31 s) and `72 2F 54 45` (node 0x09, 62
  bytes, once in the pass). Meaning unknown.

No public protocol with this layout was found. SPUTNIX's UniCAN was an obvious candidate; its
specification could not be reached, so it was not compared.

## Node 0x11 block (105 bytes, little-endian)

| Offset | Type | Values in the pass | Meaning | Confidence |
|---|---|---|---|---|
| 0x00 | u32 | 0x32C18A17 ... | satellite clock, seconds since 2000-01-01 00:00 UTC | **confirmed**: 1 - 3.5 s behind the reception time in all 4 blocks that have it |
| 0x04 | 14 bytes | `08 00 FF 59 00 00 00 05 A4 FF 06 01 00 00` | | unknown (constant) |
| 0x12 | u8 | 12, 15, 13, 16 | | unknown |
| 0x13, 0x17 | u32 x2 | 435300000, 435300000 | radio frequencies, Hz | **confirmed** value (the frequency received); which is RX and which TX: unknown |
| 0x1B | u32 | 2400 | bit rate | likely |
| 0x1F | u32 | 38400 | bit rate | **confirmed** value (the rate received); role unknown |
| 0x23, 0x27 | u32 x2 | 9600, 9600 | bit rates | **confirmed** value (SatNOGS' other mode); roles unknown |
| 0x2B | 5 bytes | `02 08 13 08 08` | | unknown (constant) |
| 0x30 | u32 | 535 | | unknown (constant) |
| 0x34 | u32 | 350550, 350582, 350630, 350660, 350690 | CAN messages sent down | **confirmed**: the steps 32, 48, 30, 30 are exactly the messages received in between (30 per node 0x11 block, 18 for node 0x09's, 2 of node 0x08) |
| 0x38 | u32 | 1403 | | unknown (constant) |
| 0x3C | s8 x2 | -58, -58 | | unknown (constant) |
| 0x3E | s8 x3 | 61, 50, -61 | a unit vector x 100 (length 0.997), constant | likely; its target unknown |
| 0x41 | s8 x3 | -3, 0, 0 ... -4, 0, -2 | angular rate, 0.1 deg/s, body axes | likely: size and direction agree with how the next vector turns (0.27 - 0.48 deg/s, 3 - 7 deg left over per 31 s; one 0.1 deg/s step is 3 deg) |
| 0x44 | s8 x3 | -63, -15, 76 ... -70, -71, -7 | a unit vector x 100, body axes | **confirmed** as a unit vector (length 0.998 - 1.001 in all 6 blocks); to what it points (Sun, Earth, magnetic field ...) unknown |
| 0x47 | 4 bytes | `00 01 00 01` | | unknown (constant) |
| 0x4B | s8 x8 | 31, 15, 22, 12, 37, -128, 22, 13 at the start | temperatures, deg C; -128 = no sensor | likely: none rises and six of the seven fall by 1 deg while the satellite is in the Earth's shadow; sensor places unknown |
| 0x53 | 10 bytes | `00 00 B0 00 A0 00 10 00 04 00` | | unknown (constant) |
| 0x5D | 12 bytes | 0 | | unknown |

![Values over the pass](img/hors-telemetry.png)

## Node 0x09 block (62 bytes)

Received once, so nothing can be compared between blocks.

| Offset | Values | Meaning | Confidence |
|---|---|---|---|
| 0x00 | 0x32C18A3B = 20:10:35 UTC | satellite clock | **confirmed** (1 s behind the reception) |
| 0x21 | u16 9900 | | unknown |
| 0x25 | u16 280 | | unknown |
| 0x29 | s8 -127, 127, -127 | | unknown |
| 0x2C | u16 3942, 3981, 4013 | | unknown (would fit Li-ion cell voltages in mV; one sample proves nothing) |
| 0x32 | u16 907, 1470 | | unknown |
| rest | mostly 0 | | unknown |

## Other messages

| Node, type | Data | Meaning | Confidence |
|---|---|---|---|
| 0x08, 0x91 | `1A 0C 19 14 0A 13 00 00` | date and time, binary: 2026-12-25 20:10:19 UTC | **confirmed** (received at 20:10:20) |
| 0x08, 0x2F | u32 20368, 60.1 s later 21138 | | unknown (12.8 per second between the two) |
| 0x32, 0xE0 | u32 address 0x580 ... 0x5B8, 4 bytes | a piece of memory or of a log, sent in one burst of 14 | likely |

In the node 0x32 data, 0x584 and 0x5A4 hold the times 19:49:46 and 19:49:47 UTC in the same clock format
(likely), 20 minutes before the reception, and 0x580 and 0x5A0 read as the floats 19.79 and 19.41: it looks
like a log of 32-byte records, one a second. What it logs is unknown.

## Example

    node 11 block, received 2026-12-25 20:11:03 UTC, CRC-32 ok
      sat clock 2026-12-25 20:11:00 UTC
      radio 435.300 / 435.300 MHz
      2400 / 38400 / 9600 / 9600 bd
      350630 CAN msgs sent
      temp? 30 15 21 12 37 - 22 12 C
      turn rate? -0.4 0.0 -0.1 deg/s
      unit vector -0.77 -0.56 0.31
      00: 54 8a c1 32 08 00 ff 59 00 00 00 05 a4 ff 06 01
      10: 00 00 0d a0 26 f2 19 a0 26 f2 19 60 09 00 00 00
      20: 96 00 00 80 25 00 00 80 25 00 00 02 08 13 08 08
      30: 17 02 00 00 a6 59 05 00 7b 05 00 00 c6 c6 3d 32
      40: c3 fc 00 ff b3 c8 1f 00 01 00 01 1e 0f 15 0c 25
      50: 80 16 0c 00 00 b0 00 a0 00 10 00 04 00 00 00 00
      60: 00 00 00 00 00 00 00 00 00

## What would settle the rest

- A pass in sunlight: a Sun vector would show itself in 0x3E or 0x44, the temperatures would rise.
- More node 0x09 blocks: values that sag in the shadow and recover would be battery voltages.
- Hors 2 and Yarilo 3 / 4 (same makers): not received here yet, so it is not known if they use the format.

## Sources

1. [prokosmos.ru, 2023-10-13](https://prokosmos.ru/2023/10/13/sozdannie-rossiiskimi-studentami-sputniki-prigodilis-v-morskom-i-rechnom-flote): builders, payloads
2. [bsail.ru, Khors 1 and 2](https://bsail.ru/?lang=en&page_id=2881): size, payloads, 435 - 440 MHz 9600 bit/s command link; [Gunter's Space Page](https://space.skyrocket.de/doc_sdat/khors-1.htm)
3. [SatNOGS DB, Hors 1](https://db.satnogs.org/satellite/EDLR-2585-4091-5222-0195/)
4. [libre.space launch thread](https://community.libre.space/t/soyuz-2-1b-fregat-vostochny-launch-2023-06-27-11-34-utc/10446): pages 7 and 8, no format
5. [Habr, Bauman MSTU on Yarilo 1 and 2](https://habr.com/ru/companies/bmstu/articles/542158/): the earlier satellites send orientation, angular rates, temperatures and battery state; no format
