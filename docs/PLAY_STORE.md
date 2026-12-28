# Google Play release checklist

## Builds

CI builds both flavours from one source on every run:

| Flavour | File | Updates | Lab link PIN |
|---|---|---|---|
| `github` | `SatHunterSDR.apk` (GitHub releases) | updates itself from the GitHub releases | fixed default (1027) |
| `play` | `SatHunterSDR-play.aab` (upload to Play Console) | through Google Play only | random each time unless set |

In both, the lab link is off until "Lab testing mode" is ticked in Settings; until then nothing listens on the network.

The `play` manifest has no `REQUEST_INSTALL_PACKAGES`, `UPDATE_PACKAGES_WITHOUT_USER_ACTION` or
`SYSTEM_ALERT_WINDOW` (Play forbids an app updating itself outside Play); CI fails if one appears. Both
target API 36 (required for new apps and updates since 2026-08-31). The Settings -> About ->
"Open-source licences" page is generated in CI by `tools/make_licenses.py`.

The `.aab` is signed with the release key; in Play Console enrol in **Play App Signing** and register this
key as the **upload key** (Google then holds the app signing key). Keep the GitHub APK signed with the
release key as before; the two builds are separate installs only if their signatures differ, so a phone
moves from the GitHub APK to Play by uninstalling first.

## Play Console

- Account: organisation (RF Sparkling Kft.) needs a D-U-N-S number; a personal account created after
  2023-11-13 must first run a closed test with at least 12 testers opted in for 14 days in a row.
- App name: **SatHunterSDR**. Package: `io.z2labs.sathunter` (cannot change after the first upload).
- Category: Tools (or Communication). Tags: ham radio, SDR, satellite.
- Privacy policy URL: https://github.com/z2labs/SatHunter-SDR/blob/main/docs/PRIVACY.md
- Data safety: no data collected, no data shared. Location is used on the device only (the form treats
  data that never leaves the device as not collected). Data in transit: HTTPS for SatNOGS and CelesTrak.
  From the version with "Share with SatNOGS" on (opt-in): declare **approximate location** (middle of a 2 x 1 degree
  square) and **user ID** (callsign or station name typed in) as collected and shared, optional, for app functionality,
  encrypted in transit.
- Permissions to explain: location (ground station position for pass prediction and Doppler; foreground
  only), USB host (the SDR receiver), internet (satellite data).
- Content rating questionnaire: utility, no user-generated content shared with others, no ads.
- Target audience: 18+ (or 13+), not designed for children.
- Store listing: short description, full description, icon 512x512, feature graphic 1024x500, at least
  2 phone screenshots (receiver with waterfall, pass list, map, decoded SSTV/APRS).

## Licences

SatHunterSDR is GPL-3.0-or-later; every Play release must have its source tagged on GitHub (the CI
release tag). Bundled code: Rust crates (MIT / Apache-2.0 / BSD / MPL-2.0 for rtl-sdr-rs, all compatible),
Luau (MIT), AndroidX and Kotlin (Apache-2.0). Data: SatNOGS DB (CC BY-SA 4.0, credited in About),
CelesTrak, Natural Earth (public domain).

## Store listing (English)

Plain text: the Play Store shows no Markdown or tables, so the checklist style of the README is done
with ✅ / 🔜 at the start of the lines. Full description max 4000 characters; no emoji in the title.

**Short description (80 chars max):**
Point your phone at the sky: hear and decode real satellites with a USB SDR

**Full description:**
SatHunterSDR turns your Android phone and a USB radio stick into a satellite ground station. Pick a satellite: the app tunes to it, follows its Doppler shift, sets the right decoder by itself and shows you where to point the antenna.

Built for classrooms, radio amateurs and anyone who wants to hear a satellite with their own antenna. No hardware yet? A built-in simulator plays a whole pass.

📡 FIND
✅ Pass predictions for amateur satellites and CubeSats (SatNOGS DB, CelesTrak)
✅ Health score from real SatNOGS reception, so beginners don't chase dead satellites
✅ Sky radar that turns with your phone, and an aim mode for the antenna
✅ World map with footprint and ground track, also offline

📻 RECEIVE
✅ Automatic Doppler tracking through the whole pass
✅ Fast spectrum and waterfall with satellite names on it: tap a name to tune
✅ NFM, WFM, AM, USB, LSB and CW
✅ Interference suppression: noise blanker and notches

🛰️ DECODE
The decoder and its bit rate are chosen for you.
✅ CW (Morse) beacons and APRS packets, with stations on the map
✅ SSTV pictures (Robot 36, PD120)
✅ FSK / GFSK / GMSK telemetry (AX.25, G3RUH) at 1200-9600 bd and other rates
✅ USP: the SPUTNIX family of CubeSats
✅ HUNITY, MRC-100 and the SMOG satellites from Hungary
✅ Geoscan: telemetry in plain words, pictures assembled from packets
✅ Hors 1 telemetry, GomSpace AX100, BPSK and LoRa
✅ Your own decoders as small Luau plugins

🌍 TAKE PART
✅ Optional: share decoded frames with the SatNOGS database, where satellite teams can use them (off until you turn it on)
✅ Field test button: records a whole pass with log, IQ and screenshots into one zip
✅ IQ recordings open in SDR++

🔬 MEASURED, NOT PROMISED
✅ 562 frames from 34 satellites in one December day outdoors, on its own, with a home-made antenna
With an RTL-SDR Blog V3 and a Spacewalker LNA 434:
✅ System noise figure 2.0 dB at 436.6 MHz
✅ Morse decoded down to -145 dBm
✅ 90 % of APRS packets at -122.5 dBm
✅ Doppler held within ±13 Hz in a simulated overhead pass
Decoded from real satellites in the field: CANVAS, UmKA-1, SPIRONE, SPRITE, SNUGLITE, BISONSAT, TIGRISAT, UNISAT-7, Geoscan-5, HUNITY and more. Reports are on GitHub.

🔌 WHAT YOU NEED
• A phone with USB OTG
• An RTL-SDR (R820T / R828D): the best place to start
• Or a HackRF One, or an ESP32 board (the app installs its firmware): experimental
• A 70 cm or 2 m antenna; a low-noise amplifier helps a lot

❤️ FREE AND OPEN
Free and open source (GPL-3.0). No ads, no tracking. Works offline once the satellite data is downloaded.

This is a beta: tell us what you heard, and what you didn't.
Source code, measurements and help: github.com/z2labs/SatHunter-SDR

## What's new, 0.2.0-beta19 (500 chars max)

**en-US**

• Many new decoders: USP, HUNITY / SMOG, Geoscan, Hors 1, BPSK, AX100, LoRa
• The decoder now sets itself for each satellite
• More sensitive 9600 bd reception
• Tap a satellite's name on the spectrum to tune to it
• Interference suppression
• Optional: share decoded frames with SatNOGS (off by default)
• Phone load and temperature statistics
• Many stability fixes

**hu-HU**

• Sok új dekóder: USP, HUNITY / SMOG, Geoscan, Hors 1, BPSK, AX100, LoRa
• A dekóder magától beáll minden műholdhoz
• Érzékenyebb 9600 bd vétel
• Koppints a műhold nevére a spektrumon, és ráhangol
• Zavarszűrés
• Választható: a vett csomagok megosztása a SatNOGS-szal (alapból ki)
• Telefonterhelés- és hőmérséklet-statisztika
• Sok stabilitási javítás
