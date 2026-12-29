# Decoder search on real recordings, 2026-12-28 / 29

A genetic search (`tools/lab/evolve.py`) tried decoder constants and decoder variants on our own IQ recordings
overnight (24 threads, about 11 hours), then on the 9k6 Geoscan recordings again for 2 hours. Noise was added to each
recording until the decoder of beta 20 lost part of the frames. Satellites marked *check* were not used in the search.

## Result: beta 20 against the new decoders

Same recordings, same added noise (`tools/lab/ab_bench.py`). "Noisy": frames per run over all noise levels;
"clean": frames of the recordings as they are; "unconfirmed": frames found that nothing else confirms.

| Decoder | Recordings | Noisy | Clean | Unconfirmed | CPU |
|---|---|---|---|---|---|
| AX100, search | 4 | 134.2 -> 161.4 | 137 -> 144 | 0.2 -> 0.2 | x1.26 |
| AX100, *check* | 4 | 32.6 -> 43.8 | 41 -> 45 | 0.0 -> 0.0 | x1.12 |
| BPSK, search | 1 | 31.2 -> 37.0 | 35 -> 35 | 0.2 -> 0.2 | x1.41 |
| BPSK, *check* | 2 | 8.6 -> 23.8 | 13 -> 13 | 0.0 -> 0.0 | x1.60 |
| 9k6 G3RUH, search | 13 | 74.0 -> 103.6 | 117 -> 126 | 3.6 -> 2.4 | x1.15 |
| 9k6 G3RUH, *check* | 1 | 0.2 -> 2.0 | 1 -> 1 | 0.0 -> 0.0 | x0.92 |
| 9k6 Geoscan, search | 16 | 425.8 -> 496.8 | 469 -> 478 | 26.8 -> 23.0 | x0.79 |
| 9k6 Geoscan, *check* | 3 | 1.2 -> 1.2 | 4 -> 4 | 0.8 -> 0.5 | x1.09 |

The search rows are what the constants were fitted to, so they are on the optimistic side. The check sets for G3RUH and
Geoscan hold too few frames to prove a gain; they only show no loss.

## What changed

- **AX100**: a second pass with the phase taken from the first decisions, unreliable bytes given to Reed-Solomon as
  erasures, other detector constants. The burst gate stays (a lower one gave a little more for twice the CPU).
- **BPSK**: two demodulators side by side. The narrow carrier loop wins on weak signals but lost 2 of 5 frames of a
  strong CRIMSON-1 burst, because it locks more slowly; so the quick one stays beside it.
- **G3RUH**: second pass, and the CRC used to choose between the best path of the Viterbi detector and its runner-up
  paths. A repaired frame must have a valid AX.25 header, and it is never sent to SatNOGS.
- **Geoscan**: its own burst gate and detector constants; a second pulse shape when the first finds nothing (without it
  two weak Geoscan-6 packets were lost).

## Not taken over

- **Hors 1**: 47.5 -> 60.2 frames with a slower bit clock loop, but there is only one recording to judge by.
- **Geoscan, repair with runner-up paths**: more frames, but three times as many unconfirmed ones.
- The first Geoscan night was thrown away: the bench did not have the app's plausibility filter for repaired packets.

Checked with the unit tests and `tools/lab/iq_regression.py` (all cases at or above the baseline; Geoscan-6 2 -> 3,
CRIMSON-1 27 -> 30, ASRTU-1 in the AIST-2T-2 file 3 -> 7).
