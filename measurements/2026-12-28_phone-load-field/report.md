# Phone load in the field: temperature, CPU, memory

23 hours of unattended reception outdoors, 2026-12-27 13:00 to 2026-12-28 12:45 local time (UTC+1), locator JN97.
The phone stayed cool (16.7 °C at most) and the app used a little more than one of its eight cores, whatever it
was receiving. It decoded 562 frames from 34 satellites in that time.

| | |
|---|---|
| Phone | Android phone, eight cores, screen on, on 230 V power through a USB hub (battery at 100 %) |
| Receiver | LNA, RTL-SDR, hand-made 70 cm Moxon, fixed, pointing up |
| App | SatHunterSDR 0.2.0-beta19-rc8 to rc12, all automatic decoders on |
| Control | `tools/lab/field_smart.py` over the lab link: sweeps the band, tunes to what it hears |
| Samples | 1738, one about every 30 to 60 s |

![Temperature, CPU load, memory and decoded frames](load.png)

## Results

| | Mean | 95 % of the time under | Maximum |
|---|---|---|---|
| Battery temperature | 10.4 °C | 13.2 °C | 16.7 °C (28 Dec 12:42) |
| CPU, whole app (100 % = one core) | 115 % | 128 % | 158 % (28 Dec 11:41) |
| CPU, signal processing thread | 11 % | 23 % | 26 % |
| CPU, sensitive 9k6 detector | 1.5 % | 8 % | 52 % |
| Memory | 166 MB | 271 MB | 313 MB |

- **CPU**: steady day and night. Busy hours were not clearly heavier than quiet ones (correlation with the frames
  per hour: 0.15). Signal processing is a small part; most of the rest is probably drawing the spectrum and the
  waterfall, which was not measured separately.
- **Memory**: rises and falls between about 100 and 310 MB, with no lasting growth.
- **Temperature**: probably follows the weather. The rise at noon on the 28th came with the day's warmest hours.

## What it received meanwhile

Frames in the log of the control script; the satellite is the one the phone was tuned to, or the one named by the
call sign. "-" : no call sign was read from the packets.

| Satellite | Frames | Decoder | Call sign | First heard (local) |
|---|---|---|---|---|
| Hors 3 | 96 | Hors | - | 27 Dec 22:14 |
| Geoscan-5 | 93 | Geoscan 9k6 | - | 27 Dec 15:24 |
| Geoscan-2 | 62 | Geoscan 9k6 | - | 27 Dec 15:34 |
| SPRITE | 53 | 9k6 FSK | SPRITE | 27 Dec 21:57 |
| CANVAS | 50 | 9k6 FSK | LASP | 28 Dec 12:40 |
| CRIMSON-1 | 29 | BPSK | 9V1CRM | 27 Dec 20:59 |
| UNISAT-7 | 26 | 9k6 FSK | II0US | 28 Dec 00:12 |
| SPIRONE | 20 | 9k6 FSK | - | 28 Dec 00:44 |
| NETSAT 2 | 19 | 9k6 FSK | - | 27 Dec 18:46 |
| Geoscan-4 | 18 | Geoscan 9k6 | - | 28 Dec 03:14 |
| Geoscan-1 | 14 | Geoscan 9k6 | - | 27 Dec 14:52 |
| SNUGLITE | 9 | 9k6 FSK | - | 27 Dec 20:06 |
| TIGRISAT | 9 | 9k6 FSK | HNATIG | 28 Dec 02:21 |
| KuzGTU-1 | 6 | USP | RS47S-1 | 27 Dec 21:31 |
| BISONSAT | 6 | 9k6 FSK | N7SKC | 28 Dec 12:27 |
| GRBBeta | 6 | 9k6 FSK | HA2GRB | 28 Dec 12:34 |
| ALSAT 1N | 5 | 9k6 FSK | - | 27 Dec 16:35 |
| CubeSX-HSE-3 | 5 | USP | RS42S-1 | 27 Dec 21:41 |
| InnoSat3 | 4 | Geoscan 9k6 | - | 27 Dec 15:39 |
| SATURN | 4 | other | RS43S | 27 Dec 19:50 |
| CloudCT-Precursor | 4 | 9k6 FSK | DP2CTP | 27 Dec 23:07 |
| TOM-3 | 4 | 9k6 FSK | DP2TOC | 27 Dec 23:17 |
| TEVEL2-8 | 3 | BPSK | - | 27 Dec 23:02 |
| 239Alferov | 2 | Geoscan 9k6 | - | 27 Dec 14:59 |
| NETSAT 1 | 2 | 9k6 FSK | - | 27 Dec 17:07 |
| Hors 1 | 2 | Hors | - | 27 Dec 21:50 |
| TOM-2 | 2 | 9k6 FSK | DP2TOB | 27 Dec 23:24 |
| Geoscan-3 | 2 | Geoscan 9k6 | - | 28 Dec 04:32 |
| Altair | 2 | other | RS65S | 28 Dec 08:25 |
| SAL-E | 1 | 9k6 FSK | KK6HIT-6 | 27 Dec 13:48 |
| Sharjahsat-1 | 1 | 9k6 FSK | A60UOS | 27 Dec 22:03 |
| TOM-1 | 1 | 9k6 FSK | DP2TOA | 27 Dec 23:23 |
| INHA-RoSAT | 1 | 9k6 FSK | ABCDEO | 28 Dec 11:41 |
| NIGHTJAR | 1 | 9k6 FSK | XX0UHF | 28 Dec 12:15 |

## Limits

- This is not a heat test: it was winter, and the sensor is the battery's, not the processor's. Summer sun and a
  case will be much warmer.
- No samples from 08:29 to 11:21 on the 28th: the laptop running the script was asleep. The phone went on
  receiving; its 18 Hors 3 frames from 08:34 were fetched afterwards.
- The list leaves out one satellite and packets whose sender is not identified.
- Raw samples: [samples.csv](samples.csv).
