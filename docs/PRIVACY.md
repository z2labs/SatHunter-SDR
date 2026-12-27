# SatHunterSDR privacy policy

*Effective 2026-12-04. Applies to the SatHunterSDR Android app (package `io.z2labs.sathunter`) published
by Z2Labs / RF Sparkling Kft., Hungary.*

**SatHunterSDR does not collect, store on any server, sell or share personal data.** It has no account,
no analytics, no advertising and no crash reporting service.

## What the app uses, and where it stays

| Data | Why | Where it goes |
|---|---|---|
| Location (GPS or network, only when you allow it) | to compute satellite passes, look angles and Doppler for your position | stays on the phone; never sent anywhere |
| USB device access (the SDR receiver you plug in) | to receive radio signals | stays on the phone |
| Radio recordings, decoded frames and pictures | your own recordings | saved on the phone only when you ask; shared only if you share them |
| System statistics (CPU, memory, battery, Wi-Fi signal and speed; no network name) of the last 7 days | to see whether the phone keeps up | stays on the phone |
| Settings | your preferences | stays on the phone |

## Network connections

The app downloads public satellite data from **SatNOGS DB / SatNOGS Network** (Libre Space Foundation,
db.satnogs.org, network.satnogs.org) and **CelesTrak** (celestrak.org). These requests contain no personal
data and no location; the servers see the phone's IP address like any web request.

The optional **lab testing mode** (Settings, off by default) opens a PIN-protected connection on your local network
for measurement software on your own PC; nothing leaves your network.

## Children

The app is not directed at children under 13.

## Contact

Zoltan Doczi, RF Sparkling Kft. - issues: https://github.com/z2labs/SatHunter-SDR/issues

Changes to this policy are published in this file (history: the repository's commit log).
