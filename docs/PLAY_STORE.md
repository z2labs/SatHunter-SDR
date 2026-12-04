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

## Store listing draft (English)

**Short description (80 chars max):**
Track and decode amateur satellites with an RTL-SDR: passes, Doppler, APRS, SSTV.

**Full description:**
SatHunterSDR turns an Android phone and a USB RTL-SDR receiver into a satellite ground station.

- Pass prediction for amateur and CubeSat satellites from SatNOGS DB and CelesTrak, with look angles,
  a radar view, a world map and the compass to aim your antenna
- Automatic Doppler tracking while a satellite passes
- Spectrum and waterfall, NFM / WFM / AM / USB / LSB / CW reception
- Built-in decoders: APRS and AX.25 (1200 bd AFSK, 9600 bd G3RUH), SSTV pictures (Robot 36, PD120 and
  more), CW, satellite telemetry through plugins
- IQ recording for later analysis
- Works offline once the satellite data is downloaded
- Free and open source (GPL-3.0), no ads, no tracking

Needs a USB OTG capable phone and an RTL-SDR (R820T/R828D) receiver; an LNA and a 70 cm / 2 m antenna
are recommended.
