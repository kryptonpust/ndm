# Playing early, and choosing torrent files

## Playing a file that is still arriving

"Play" in the app, `ndm play ID [--file N]`, or `POST /jobs/{id}/play`, which returns a link for a media player.

- **It is asked for.** For HTTP, "Play as soon as possible" (`Policy::play_early`, `ndm get --play-early`) is off unless ticked: in the add dialog, for links that look like media or do not tell, or later in the details of a running download (`PUT /jobs/{id}/play-early`), which changes over without fetching anything twice. `ndm play` on a running download switches it on.
- **HTTP, when on:** short pieces from the front, and the end of the file early, where many MP4 files keep their index. A download with checksums is fetched in order too, so that hashing keeps up.
- **The play icon** is shown only where it works: a finished video or audio file (by name, `ndm_types::media`), or one that is arriving from the front.
- **Torrents:** librqbit already fetches the first and last piece of a file first, then the rest in order.
- **Skipping ahead** works: the answer waits where bytes are missing, and they are fetched before anything else (`SegmentMap::prefer`; a librqbit stream for torrents).
- **The link** is `http://127.0.0.1:PORT/SECRET/NAME`. The listener starts with the first link; it is the daemon's only HTTP port, on loopback only. Players cannot send a token, so the 128-bit secret in the path lets them in: whoever has a link can read that file until the daemon stops, or until nothing has asked for the link for 12 hours. Agents cannot ask for links.
- **The player:** on Linux the default program for the file type if it opens links, else mpv, VLC, ... Finished files are opened as files. The macOS (IINA, VLC, QuickTime Player) and Windows (VLC, mpv, Windows Media Player) variants have not been run.

**Servers that cannot send parts of a file:** nothing can be played before the end, NDM uses one connection, and a pause starts over. The details pane and `ndm status` say so as soon as it is known; there is no tick and no icon then. Pausing one asks first in the app, "Pause all" leaves it running and says so, and `ndm pause` wants `--force`. (A closing download window or an unmet condition still stops it without asking.)

A paused download cannot be played, only its finished torrent files.

Measured with a 43 MB MP4 whose index is at the end, from a server that needs about 22 s for all of it: first picture after 1.4 s, the picture at 0:50 after 2.8 s.

## Choosing files

The same list in the add dialog and behind "Choose files…" (`ndm_view::Picker`): search by words (`s01 .mkv`), folders with a checkbox, Shift-click for a range, natural order (e2 before e10). "Select these" acts on what the search shows.

**First.** The arrow marks files to download before the others (`first` in the API, `ndm files ID --first 3`). The driver is given only those until they are complete, then all selected ones.

**After it has finished.** "Get more files…", `ndm files ID --select 4-9` or `--all`, or adding the same torrent again: the job goes back to the queue for what is missing. Files it has are checked, not fetched again. The earlier receipt is kept meanwhile, so that:

- **Cancel** returns the job to finished as it was, and removes only the unfinished new files;
- **Remove from list** keeps the files that were finished before. (For a torrent that never finished it still removes the folder, after asking.)
