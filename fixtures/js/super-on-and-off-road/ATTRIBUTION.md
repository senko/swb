# Attribution: Super On-and-Off Road

The files in this directory (`files/`) are a copy of the game "Super
On-and-Off Road": its page, style sheet, 17 scripts, web font, and the
answers of its server (`api/status.php`, `api/records.php`) that the game
asked for in the capture.

- Author: https://github.com/elkarrde
- Source: https://iso3200.net/super-on-and-off-road/
- Captured on 2026-12-07 (`fixture.json`).
- The author gave the owner of swb permission to include the game in this
  repository, with attribution. The permission covers this repository only.
  The MIT license of swb does not apply to the game's files. Do not copy
  them out of this repository without the author's permission.
- The scripts of the game are used for tests of swb's Canvas 2D (milestone
  M18). swb does not ship them.
- `manifest.json` has one entry that the capture did not make: the URL
  `https://iso3200.net/super-on-and-off-road/?demo` serves the same page
  body as the main URL (the game's demo race starts on `?demo`). It adds no
  file.
- `records.php` is the high-score table of the game at the time of the
  capture, with the players' nicknames replaced by `PLAYER 01` to
  `PLAYER 19` (the times, cars and dates are as captured).

Font: "Press Start 2P", Copyright 2012 The Press Start 2P Project Authors
(cody@zone38.net), design by Cody "CodeMan38" Boisclair. It is licensed
under the SIL Open Font License 1.1. The license text is in `OFL.txt` (the
file that the site serves as `fonts/OFL.txt`). The WOFF2 file in `files/` is
the unchanged copy that the site serves.

The same game, captured with JavaScript off, is in
`fixtures/pages/super-on-and-off-road/` (the page, the style sheet and the
font); it has the same attribution.
