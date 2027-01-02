# Changelog

## [1.9.0] — UNRELEASED

### Added

- **The online key service can supply the host certificate** that a drive needs to open a Blu-ray or UHD when its firmware is not unlocked. It is asked only when the keydb has no certificate that works, or is not used. A key service without certificates changes nothing. (CLI, app, server)
- **The BD+ files of a disc are sent to the key service you entered, when that service asks for them.** They are the files `*.svm` of the disc's `BDSVM` folder, unchanged, and can be more than 100 MB. They go out once per disc, in the background, also when the service has no key for the disc; nothing waits for them. From a drive they are read while the keys are looked up, which can take half a minute, and need as much memory until they are sent. A disc whose keys are in your keydb is not sent anywhere. (CLI, app, server)
- **`freemkv info -v` tells what an AACS disc says about itself:** whether its flags allow copying and analog output, the ID of its content certificate, and how many host certificates and drives its MKB revokes. A UHD says only the last, as the format of its other files is not published. For a pressed disc in a drive it also gives the disc's serial number, which few discs have. That number can identify your copy, so it is shown there only: it is not in the log, in what `--share` captures, or in what a key service is sent. (CLI only: the app and the server do not show these)
- `freemkv info -v` takes `--key-url` and `--key-auth`, as a rip does. (CLI only: the app and the server have their own settings)
- **The container can give its files to a user of yours:** set `PUID` and `PGID`, and `UMASK` for the permissions, as with other containers. Disc images, videos, folders, logs and settings then belong to that user, and what is already in `/config` and `/staging` is given to them at start; `/output` is not touched. Without them nothing changes: the files belong to root. `RIP_USER`, which never worked in this image, is gone. (server only: its container)
- **FreeBSD: a command-line build for FreeBSD 15 on x86_64**, `freemkv-cli-x86_64-freebsd` (#144). It reads drives through CAM, as `disc://` or `disc:///dev/cd0`. New, and not yet tried on a real drive. INSTALL.md tells how to let a normal user open the drive. (CLI only: there is no FreeBSD app or server)

### Changed

- **Host certificates come from the same key sources as the keys, in the same order.** With only the online key service chosen, the certificates of a keydb on the disk are no longer used; choose "Local keydb, then online" in the app, or give `--keydb` together with `--key-url`, to use both. The server uses the one key source picked in its settings. (CLI, app, server)
- **Whether the disc requires bus encryption is shown** in `freemkv info`, the app's disc information and log, the server's dashboard and log, and the disc structure report, as "Bus Encryption Required": Yes, No, or Unknown when the disc's certificate cannot be read. (CLI, app, server)
- **An online key service must speak version 1 of the key service protocol** ([PROTOCOL.md](https://github.com/freemkv/freemkv-keysources/blob/main/PROTOCOL.md)). Its address is the base address of the service; a saved one that ends in `/decode` works on without a change. The service can give Unit Keys only, and the title of the disc is no longer sent to it; VUKs in a keydb still work. (CLI, app, server)
- **A key service that does not accept the token** is told apart from one that has no key for the disc: the first is E7029, and the server's message says to check the password. (CLI, app, server)
- **"Test the keyserver"** asks the service whether it accepts the address and the password. Any answer at all counted as good. (server only: the app has its own test)
- Internal: the tests take the engine's single recovery rules from its test interface, so that the engine can stop exporting them. Nothing changes in a rip. (CLI, app, server)
- **Debug log: lines about a disc's file system, titles and encryption are marked `udf`, `titles`, `css` or `aacs`** instead of `freemkv`. `--log-level`, Log detail in the app and the server's Debug logging show them as before. A filter of your own, in `RUST_LOG` or `AUTORIP_LOG_LEVEL`, must name them to show them. (CLI, app, server)
- **Drive and disc reports from `freemkv info --share`** now go to [freemkv/freemkv](https://github.com/freemkv/freemkv/issues), the repository of freemkv itself. (CLI only: the app and the server have no such report)

### Fixed

- **Decrypted folder: progress is shown.** The bar stayed at 0%, the output size at 0 B and the read rate at "not reported" until the folder was finished, though it was being written; the command line drew no progress line. Drives, disc images and disc folders were all affected, on Windows, macOS and Linux. (CLI, app only: the server writes no folders)
- **A keydb.cfg that is not where the app looks for it** is named in the log with its full path. The log only said "no entry", the same as for a keydb without the disc. (app only: the CLI takes the path from `--keydb`, the server has its own message)
- **Flatpak: a rip to a folder the Flatpak has no access to is refused.** It was written to memory, reported as finished, and gone when the app closed. The Videos folder is made when there is none. (CLI, app only: the server has no Flatpak)
- **Flatpak and Snap: the computer stays awake during a rip.** The sandbox kept freemkv from holding off sleep. (app only: the command line in these packages still cannot)
- **Linux: Open and the other commands that wait for an eject are greyed out while the disc is ejected,** and Open on a drive of the start screen is named in the log at once. (app only: the macOS and Windows interfaces already did)
- **Linux: quitting with Settings open keeps the changes made in it.** (app only: the macOS and Windows Settings have OK and Cancel)
- **Linux: Browse no longer freezes the window** when the output folder is on a share that does not answer, and a picked or dropped file or folder whose name is not UTF-8 is refused; a folder with a changed name was written beside it. (app only: the command line takes its paths as typed)
- **Linux: `freemkv gui <file>` opens the file when the app is already running.** It only brought the window to the front. Such a second start also no longer moves the log file of the running app away. (app only: the command line opens no window)
- **A file dialog that cannot be opened** says so in the log; nothing happened at all. (app only: the Windows interface; Linux already did)
- The Browse dialogs of Settings hold the Settings window while they are open, so a folder chosen after OK is no longer lost. (app only: the Windows interface)
- **A file whose name is not valid Unicode** opened with the app no longer keeps it from starting: the window opens, and the log says that the source cannot be read. (app only: the Windows interface)
- **"Show in Explorer" opens the folder of the rip** instead of its parent folder with it highlighted, also for a destination typed with forward slashes. (app only: the Windows interface)
- **Language "Auto" follows the Windows display language** at startup. It followed the regional format, so an English Windows with German dates started in German. (app only: the Windows interface)
- **A language picked in Settings** also changes the row labels and notes of the Settings window; they kept the old language until the next start. (app only: the Windows interface; macOS and Linux already did)
- **Cancel in Settings discards a text typed just before it.** The edit was saved when the click took the cursor out of its field. (app only: the Windows interface; macOS already did)
- **Shutting down or signing out during a rip** is held up by Windows with the reason, instead of ending the rip without a question. "Shut down anyway" stops the rip as Exit does. (app only: the Windows interface; macOS already asked)
- **An "&" in a file name** is shown on the progress and result pages; it was dropped. (app only: the Windows interface)
- **The first window fits the screen.** On a laptop screen, such as 1920x1080 at 150%, it was larger than the screen, with the log or the title bar out of sight. (app only: the Windows interface)
- **After a move to a monitor with another scale,** the open Format and Titles lists are wide enough for their entries, and the icon in the title bar is sharp. (app only: the Windows interface)
- **The tick boxes of the title list** follow every click of a quick double click, and the Space key. A second quick click was ignored, which left a title ticked or unticked against the choice. (app only: the Windows interface; macOS and Linux already did)
- **Text selected in the log stays selected** when the log drops its oldest lines during a long rip. (app only: the Windows interface; macOS already did)
- **A title whose mux ended unfinished without a Stop** is reported as failed. It was called cancelled. The app removes the broken file (E9078), the command line leaves it. (CLI, app only: the server already did)
- **The summary of a rip says when titles lost data,** and names a disc that changed during the rip; only the log did. (app only: the CLI and the server have their own summaries)
- **A drive that stops answering during a multi-pass rip** ends it with an error that says to power-cycle the drive and run again. The image and its mapfile are kept. It was reported as a finished rip, or its titles were made from the half-read image. (app only: the CLI and the server have their own verdicts)
- **Stop ends the scan of a disc image,** when it is opened as well as at the start of a rip. (app only: it is the app's Stop button)
- **Decrypt threads set back to automatic** applies to the next rip. The earlier number stayed in use until the app was started again. (app only: the CLI has no such setting, the server applies its own)
- The disc information no longer shows "MKB v0" when the version of the MKB could not be read. (CLI, app only: the server does not show it)
- **Ripping into a folder never replaces an earlier file.** When `disc_t1.mkv`, or another of the run's files, is there, all of them get the same free number: `disc_t1 (2).mkv`, `disc_t2 (2).mkv`. So do the files that several titles make beside a file name. A single file named on the command line is still written to as it is. (CLI only: the app already did, the server names its own files)
- **A title chosen with `-t` is checked again when the drive is read,** as with `-t all` and without `-t`: when the disc lists other titles by then, the rip stops instead of writing another title. (CLI only: the app already did, the server has no `-t`)
- **Warnings about a rip or a disc copy are shown,** such as parts that could not be decrypted or a drive that stopped answering; they were dropped. (CLI only: the app and the server already log them)
- **The advice to run again with `--multipass`** appears only after a copy from a drive to a disc image that still has something to read. The help for exit code 3 no longer gives it for `null://`. (CLI, app only: the server has no such option)
- The progress of a disc copy no longer places damage "in movie" that is not in the main title. (CLI only: the app and the server show it differently)
- A rip whose titles were all skipped says that nothing was written and exits with 1, not 0. (CLI only: an exit code)
- With `stdio://`, a message about a wrong option goes to stderr, not into the stream. (CLI only: the app and the server have no such output)
- **A copy with parts that no key could decrypt says at its end that they are blank,** and that only a fresh copy can change that. The folder summary counts them with the unreadable data. (CLI, app only: the server has its own messages)
- A rip stopped for too much unreadable data says how much was lost. (app only: the CLI and the server have their own summaries)
- **`freemkv --help | head -1` and a file name that is not valid UTF-8 no longer end in a crash message:** the first just stops, the second is a normal error. (CLI only: the app and the server take no such arguments)
- **`update-keys` refuses an argument it does not know.** A mistyped `--keydb` was ignored, and the download replaced the default keydb. (CLI only: the app and the server have their own key settings)
- **A settings file that cannot be read is moved aside (`.json.bad`), whatever the cause,** where the next save could replace it. (app only: the CLI and the server do not use this file)
- On macOS, the free space of a volume over 16 TB is right. (app only: the CLI does not check it, the server does not run on macOS)
- **`freemkv info --share` says why a drive that is there could not be opened,** instead of "no drive found". `info -v` says why a disc's key data could not be read. `info` names languages that a disc gives by their other code (`ger`, `fre`), and no longer reports a wrong `--log-level` twice. (CLI only: the app and the server have their own disc display)
- A track that MKV itself cannot store is no longer listed with the advice to use `mkv://`. (CLI, app only: the server has its own messages)
- **A finished rip that lost video says so** on its card and in the browser's notification: how much, and how much of it is in the main title. It was a plain green "Done". (server only: its dashboard; the CLI and the app already did)
- **Settings: a save changes only what you changed.** An open page used to send every field, so it undid changes made elsewhere since, and one old value that is no longer accepted, such as a folder or an address, blocked every other save. A failed save no longer undoes another one. (server only: its Settings page)
- **Settings: editing the dots of a hidden address or password** is refused with the reason. An edited address was ignored and the page said "saved"; an edited password was stored with the dots. Spaces pasted around a password are removed, and the working and output folders can no longer be left empty. (server only: its Settings page)
- Settings: going back from a section link no longer throws away what was typed, and leaving the page during a save no longer draws it over the next one. (server only: its Settings page)
- **A settings.json that is damaged or cannot be read is no longer lost.** The server started with the default settings and the next save replaced the file. A damaged file is now kept as `settings.json.unreadable`; one that cannot be read at all is left alone, and saving is refused until it can. The Settings page and the log say so. A file saved by Notepad with a byte order mark is read. (server only: the app has its own settings file)
- **Search TMDB says why it found nothing** when TMDB was not reached, was busy or rejected the API key. It said "No matches". (server only: its dashboard; the app already did)
- Keeping the name of a held rip while changing it from movie to TV, or back, no longer gives it the number of another title. (server only: its review list)
- **Rip asks before it deletes a finished rip** of the same disc that is not in the library yet: one held for review, or waiting for its mux or its move. One click was enough. (server only: its dashboard)
- **Library and Remux say when the server does not answer,** and that what they show is the last known state. (server only: its web pages)
- **The open log of a remux** shows its last lines without reopening it, and no longer jumps to the end while you read back. An open drive or system log shows the lines written after a restart of the server. (server only: its web pages)
- A Retry that is not available stays greyed out, the Debug logging switch shows its new state at once and says when `AUTORIP_LOG_LEVEL` sets the level, and a tab in the background no longer makes the server list the staging folder every five seconds. (server only: its web pages)
- **A webhook's own `Content-Type` replaces the built-in one** instead of being sent next to it, which some receivers refuse. (server only: webhooks are its)
- **The server starts and keeps its logs when the log folder is not writable or the disk is full:** it crashed at start before, or never logged again. `autorip.log` now has a size limit (it grows to 256 MB, then starts anew and keeps one older file) in place of one file per day. (server only: its logs)
- **A second server on the same port stops before it touches anything:** it used to start work on the drives and the staging folder first. (server only: the app has no port)
- **The server's web page is up at once on a first start:** it waited for the KEYDB download. A download that fails is tried again after 15 minutes instead of a day, and a server restarted every day still refreshes its KEYDB. (server only: the app downloads the KEYDB on request)
- The notification of a rip that ends as the server stops is still sent, the last log lines are written, and "Keep logs for" set to 0 keeps every log instead of deleting them all. (server only: its stop and its logs)
- **Connected Libraries survive a power loss and a copied configuration:** the list is written safely, a damaged one is kept as `libraries.json.unreadable`, and two servers made from one `/config` no longer take each other for themselves. Title lists and TMDB searches on a connected Library have 30 seconds instead of 5. (server only: the app connects to none)
- A Windows folder with the read-only attribute is no longer reported as not writable; the attribute forbids nothing there. (server only: folder checks are its)
- The Docker Compose example keeps unfinished rips across a reboot of the host (staging was in `/tmp`), limits Docker's own log and no longer switches off the Debug button. (server only: its container)
- **Loss that cannot be measured in time is called unknown.** The log said "0.000s lost", and the webhook 0 seconds; the webhook now sends `null`. (server only: the app and the CLI give the bytes)
- **Stop ends a remux that is still being planned** when the share with its disc image hangs. It waited until the share answered. (server only: the Library's remux queue)
- **Change match to a name that differs only in capitals** works on a disk that does not tell them apart, such as most network shares. It was refused as a file from elsewhere. The new file replaces the old one, and keeps the name that one has. (server only: its Library)
- **A film or show whose title is in another script** and has no TMDB number is filed under the name of its ISO after Change match, no longer as `untitled`. (server only: its Library)
- **TV discs: loss in the second and later episodes counts.** It was neither shown nor held against the limit, and an episode that could not be made was dropped and the disc image deleted. The job is now held, with everything kept, until you accept the loss or run another pass. (server only: the mux queue)
- **"Accept & deliver" always delivers.** After a single-pass rip it left the finished file in staging and locked the disc out; after a multi-pass rip it ended with an error card. (server only: the rip queue)
- **A disc image whose mux keeps failing** is tried again after an ever longer pause, up to 15 minutes, and no longer stops the Library's remux each time. It was muxed again every 10 seconds. (server only: the mux queue)
- **Encrypted packs that no key opens** are blank in a finished copy, and the log and the result card say how many. The log said "All data recovered". Such a disc no longer counts as a clean rip. (server only: the CLI and the app have their own report)
- **A track missing from a finished file** is named on the result card, not only in the log. (server only: the result card)
- **A server restart with a finished disc still in the drive** no longer rips it again and deletes the result that waits for review or delivery. (server only: the unattended rip)
- **After a crash, a failed write or an early end of "Run one more pass"** a drive no longer stays on "ripping", a staged image no longer stays locked, and a loss can still be accepted. (server only: the rip queue)
- **A drive that drops off USB during a rip** is found again on every system and at any device path, and auto-eject opens that drive. A DVD with CSS is unlocked again before it is read on. (server only: the unattended rip)
- **"On insert: nothing": a disc exchanged for another** no longer keeps the title and the keys of the last one. (server only: the unattended rip)
- **"Copy discs without keys" with ISO output** is refused at once with the reason. It failed after the start, as an ISO is decrypted while it is copied. (server only: the setting is the server's)
- **The disk-space check** asks only for what is copied when Keep ISO is off; it refused rips that fit. (server only: the staging folder)
- The `rip_complete` webhook carries a title corrected during the rip, and damage in a title without chapters is shown with its time. (server only: the webhook and the result card)
- **Free space at the output folder** is measured again after a rip, and for a folder typed on Windows or Linux. It kept its old value, or stayed at "—". (app only: the CLI and the server have no such line)
- **Settings and About open at once** when the keydb is on a network share that does not answer; its status follows when it is read. (app only: the CLI and the server have no window)
- The app no longer repaints its whole window five times a second while it waits for a drive, a download or a lookup. (app only: the CLI and the server have no window)
- **Language "Auto"** picked in Settings takes the system's language at once. It turned to English until the next start. (app only: the CLI and the server have no such switch)
- **Closing the main window quits the app** also while Settings or About is open, and closing the TMDB search window ends its search. Escape closes it too. (app only: the macOS interface)
- **Return in the "a rip is running" question keeps ripping.** It stopped the rip and quit. (app only: the macOS interface)
- The output format and the saved output folder in the main window follow a change in Settings; Settings stays open when the language is changed during a rip; a rip's progress and a finished scan show behind an open dialog; "Show in Finder" no longer freezes the window on a slow network share; a list of five or more drives opens at its top; an unticked episode loses its file name at once. (app only: the macOS interface)
- **Opening a disc after Close during the scan at startup** waits until the drive is free, as after any other Close, and gives up on a drive that never answers. Two scans could read one drive at once. (app only: the CLI and the server do not scan at startup)
- **A disc found at startup that does not open** says why in the log. The app went back to its start screen without a word. (app only: the CLI and the server do not scan at startup)
- **A disc image is scanned once when it is opened,** not twice, and a closed source no longer keeps its scan and keys in memory. (app only: the CLI and the server do not show a disc before the rip)
- **A whole-disc output starts with no title ticked.** It asked for a title first, though it takes them all. (app only: the CLI takes the whole disc by the kind of output)
- **The warning about a rip without audio and subtitles** also comes when only one of several titles has lost all its tracks. (app only: the CLI and the server have no track boxes)
- The result of a failed rip is marked as a problem in the log, and the rip's last lines are no longer lost. (app only: the CLI and the server have their own logs)
- A TMDB result without a year stays chosen when a year is typed. (app only: the CLI and the server have no such choice)
- **A title ticked by hand takes the tracks in the preferred languages,** as the titles ticked for you do; it took every track. A second click ticks them all. (app only: the CLI and the server have no track boxes)
- **Invert unticks the tracks of a title it unticks.** They stayed ticked. (app only: the CLI and the server have no track boxes)
- The Audio and Subtitles choosers say "All" when the disc has none of the preferred languages, which keeps every track; they were blank. Subtitles also says so when only some forced subtitles are kept. (app only: the CLI and the server have no choosers)
- **Library: a remux no longer writes over an extra or an episode** that is the only MKV in its title's folder. Only a file named after its folder (or a loose file) is taken as the film; the ISO otherwise gets its own new MKV. (server only: the CLI and the app have no library)
- **Library: one odd entry no longer blocks every remux or the whole page.** System folders (`lost+found`, `@eaDir`, `#recycle`), macOS `._` files, broken links in the ISO folder and names that are not valid UTF-8 are left out of the listing. (server only: the CLI and the app have no library)
- **A library remux that loses data says so, and no longer replaces the MKV you have.** Lost bytes and left-out streams show on the row, in the last result and in the log. When an MKV is already there it stays until you choose Retry; a file finished on local staging is kept for that. A Change match keeps the old files in the same case. (server only: the library page)
- **A finished remux the share cannot put in place safely is named in the failure,** with where it is kept. (server only: the library page)
- **The deep audit no longer calls a file clean after a read error.** When the disk or share fails a read, the file is tried again later. Damage early in a long log, or while the config folder is full, is no longer missed, and a file that is cut off counts as damaged. (server only: the library page)
- **A failed TMDB search is shown as one,** with the cause (no connection, a rejected key, too many requests), in place of "No matches". (server only: the app said so already)
- **Library audit: a cut-off MKV is called cut short,** and its tracks are shown; its header was said to be unreadable. A file without a video track no longer waits for a deep audit that never comes, 720p counts as high definition, a mono track shows its channel, and an XviD or DivX file is no longer listed as VC-1. (server only: the library page)
- **Library audit: `audit.json` is smaller and survives a power cut.** The full header report is read from the file when it is opened. (server only: the library page)
- **Remux queue: Stop, Retry and failures show what really happened.** Retry after a Stop runs again instead of stopping at once. A Change match that failed shows on its title, with its kept file. A row shows the result of its newest remux, not an older one. Stop also works while a remux is being planned, a crash on a bad disc image fails that remux and not the queue, and a computer that slept no longer ends a remux as stalled. (server only: the library page)
- **Remux queue: a queue file that cannot be written is named as the reason nothing starts,** and a remux that fails at the last step because the share dropped is tried again. (server only: the library page)
- **A share that hangs no longer blocks the server's start** when remuxes are queued. (server only: the library page)
- **A TV folder that is not mounted no longer erases the audits of its episodes,** and an open page no longer downloads the whole list every minute when nothing changed. (server only: the library page)
- **Delivery: episodes keep their names when the disc image is kept too.** From a season's second disc on, only the ISO is numbered (`_2`), not every episode. (server only: the delivery from staging)
- **Delivery: films whose titles are in another script no longer share one name.** `untitled` is followed by the TMDB number; a kept ISO without one keeps its own name. Two rips whose titles differ only in capitals no longer wait for one name. (server only: the delivery from staging)
- **Delivery: a name conflict is tried again after 30 s and 2 min, then waits for Retry,** instead of every 10 seconds for ever, and a NAS's own index folder in staging no longer blocks a finished rip. (server only: the delivery from staging)

## [1.8.15] — 2026-12-30

### Added

- **Show Log File** in the Help menu and in Settings ▸ Advanced opens the folder with the log file selected. When there is none yet, it offers to turn on Debug. (app only: the CLI writes its log where you tell it to, the server shows its own)

### Changed

- **Ripping an opened ISO starts sooner:** the scan made at opening is used while the file is unchanged. (app only: the CLI and the server do not show a disc before the rip)
- When the key service answers a rip with "not found" (404), the log says whether it accepted the token. (CLI, app, server)
- **Log detail** applies as soon as it is changed, without a restart. A log over 8 MB is kept as `log.old.txt` when a new one is started; it was deleted. (app only: the CLI and the server have their own logs)
- **On Windows the log file is in `%LOCALAPPDATA%\freemkv`** now, and no longer in `%APPDATA%`; an existing one is moved there. (app only: the CLI writes to the folder it is run from)
- The log names the firmware revision and date of the drive. (CLI, app, server)

### Fixed

- **DVD: missing audio and subtitle tracks (#127).** Some DVDs hold each episode twice, once per language, on the same video, and name in each version only that version's tracks. Since 1.8.0 freemkv listed only those. It now lists the other version's tracks too, after the title's own. A preferred language still picks the version made for it. (CLI, app, server)
- **The Windows app starts again.** The 1.8.14 app, installed or portable, x86_64 or ARM, ended at launch without a message: its icon was lost when it was built, and no window can be made without it. The release build now opens the finished app before it is published, and a failure at launch shows its reason. (app only: the CLI has no window)
- **Windows without the Visual C++ runtime** can start freemkv: `VCRUNTIME140.dll` is no longer needed. (CLI, app only: the server does not ship for Windows)
- **The Windows command line opened with a double-click** stays open and says where to get the app. Its window used to close at once. (CLI only: the app opens its own window)
- **LG and ASUS drives stay unlocked when they refuse the Volume ID.** The unlock was dropped and the disc failed with E7024. The log says why the Volume ID could not be read. (CLI, app, server)
- **HD DVD: a video file stored in several places on the disc** is decrypted correctly, and video after an unreadable spot is no longer written as garbage when the key information changed there: it is blanked and counted. (CLI, app, server)
- **A rip refused because no key was found** is not looked up again when Start is pressed with nothing changed. Other titles, a whole-disc copy instead of titles or the reverse, and a changed key setting, keydb or image file are asked for. (app only: the CLI and the server have their own)
- **"Capture without keys" with an empty or unusable key service URL** says so, instead of reporting that no key was found. (server only: the setting is the server's)
- **A mux can be stopped:** the page has a Stop button for the disc image being muxed and for those waiting, also while an image is scanned or its keys are looked up. A stopped mux leaves no error and no partial file. (server only: the mux queue)
- **E9056 on external drives:** a rip or disc copy to a slow USB drive no longer fails when the drive needs more than a minute to empty its cache. A local drive now gets 4.5 minutes per flush; a network folder keeps 60 seconds. (CLI, app, server)
- **Blu-ray subtitles are no longer shown late.** Each one was stored in the file only when the next one arrived, seconds after its video, and a player that reads little ahead got it too late. The timestamps were right, so `ffmpeg -i old.mkv -map 0 -c copy new.mkv` repairs an existing file. (CLI, app, server)
- **MKV files give the size of their Segment.** It was marked as unknown, which made `mkvmerge` hang (#145). A file cut short by a Stop still has the unknown size. (CLI, app, server)
- **Error messages no longer say "Error" twice,** as in "Error: E9056 Error: …", in any language. (CLI, app, server)
- Stop, or Ctrl-C, ends the wait for host certificates from a keydb that is a pipe. (CLI, app, server)
- Stop ends the wait for a keydb on a network share that does not answer. (CLI, app, server)
- **Stop ends a drive's scan** at the next command to the drive, also when a rip scans the disc itself. It used to wait for the whole scan. (server only: the CLI and the app already did)
- **A finished disc image whose mux is stopped stays stopped,** and its card has a Start button. It used to start again after 10 seconds. (server only: the mux queue)
- **A sector that makes the drive hang** no longer ends a title rip when it is met while the keys are looked up: it counts as damage, as it does elsewhere. (CLI, app, server)
- **HD DVD: damage between an unencrypted and an encrypted part** no longer ends the rip with E7013. The video up to the next readable key information is blanked and counted, and a long unreadable spot is searched once instead of again for each read. (CLI, app, server)
- **The key service answers with a redirect, or with a status such as 400 or 405:** this is E7041 now, which says to check the URL, not E7040, which says to wait. So is a damaged compressed answer. A connection that fails after the request was sent is no longer reported as E7038, "nothing was sent". (CLI, app, server)
- More invisible characters (text direction marks) pasted with the key service's URL or token are removed. (CLI, app, server)
- **Open Disc, and dropping a file on the window,** no longer freeze the window while a slow drive or a network share answers. (app only: the macOS and Windows interfaces; Linux already did)
- **Start no longer freezes the window** when the keydb or the image file is on a network share that does not answer. (app only: the CLI and the server have no window)
- A failed update of the key database says what its error code means. (app only: the CLI already did)
- The warning at startup about a key service URL that cannot be used covers every such URL, not only one without `https://`. (server only: its log)
- The log of a waiting disc image without keys says that it is muxed by itself once the key settings or the keydb are fixed. (server only: the mux queue)
- The normal log has the lines about key lookups and opened drives. (server only: its log)
- **Moving a large file to a slow drive** on macOS and Windows is saved to the disk as it goes, so the move is not taken for stalled at the end. (server only: it moves finished files)
- **The Snap says how to allow removable drives** when the output folder refuses a write: `sudo snap connect freemkv:removable-media` (#128). (app only: INSTALL.md has it for the command line)
- The Arch Linux packages depend on `libgcc` instead of `gcc-libs`, which Arch has split up (#143). (CLI, app only: the server has no Arch package)

## [1.8.14] — 2026-12-28

### Changed

- **"Test connection" for the key service** now sends the service a real request with the token, and says whether the token was accepted. It used to check only the URL's form and look up its host, so it passed with a wrong token. A service that does not know the test request is reported as reached, with its token not confirmed. (app only: all desktop interfaces)
- **Key-service errors say what went wrong:** an unusable URL (E7035) or token (E7036), host not found (E7037), no secure connection (E7038), no answer in time (E7039), an error of the service's own (E7040) and an unreadable answer (E7041) were all E7028. The log says how far each request got, and a key source that failed shows "NO ANSWER", not "NO KEY". (CLI, app, server)
- **The app's log file** starts with the version and the system, and says when characters pasted with the key service's URL or token were removed: how many, never the text. (app only: all desktop interfaces)

### Fixed

- **A line break or invisible character pasted with the key service's URL or token** stopped every request from being sent, and each rip failed with E7028. Such characters are now removed, also from settings already saved. (CLI, app, server)
- **HD DVD with a wrong key in the keydb:** the rip stopped with E7013 without asking the key service, which is now asked. (CLI, app, server)
- **Switching to "Local keydb, then online" while a disc opens:** the key service was never asked for that disc. The refusal of the keydb-only lookup was kept as if it had been given under the new setting, so every start repeated E7022 until the disc was opened again. (app only: all desktop interfaces)
- **The online key service is asked on a disc with read errors:** when damage left too few samples of the main title, a disc missing from the keydb was refused without asking the service. (CLI, app, server)
- **After "no key" or "insert the disc", Start asks the key sources again** when the key settings, the keydb, the ticked titles or the output changed since, and after a rate limit or any other failure that may pass. (app only: the CLI and the server have their own)
- **A rip started after a scan without keys** uses a keydb, key service or token changed since the scan, and asks again for another title or output. (server only: a rip from a scanned drive)
- **A finished disc image waiting for keys** asks the key sources again every 15 minutes, or at once when the key settings or the keydb change. It used to ask every 10 seconds. (server only: the mux queue)
- **An unreadable or corrupt keydb** no longer marks a finished disc image as failed. (server only: the mux queue)
- A rip saved without keys, or waiting to be muxed, says which key-source failure is the cause, and Stop works while a staged image's keys are looked up. (server only: the mux queue)
- **Opening a disc, file or folder** no longer freezes the window on macOS and Windows; the log says when an open starts. (app only: the macOS and Windows interfaces; Linux already did)
- Failed opens, scans and conversions say what went wrong, not only an error code. (app only: the CLI already did)
- A whole-disc rip warns about a rejected `--key-url`, a `--keydb` file that does not exist is reported, and a key service whose name does not resolve just now is no longer called rejected. (CLI only: command-line flags)
- `info -v` shows why a key lookup failed. (CLI only: the info command)
- An unknown `--flag=value` is reported without its value, which could be a token. (CLI only: command-line flags)
- **Key database download:** files up to 128 MiB, pasted line breaks and invisible characters are ignored, and a bad port or a redirect loop has its own error. (CLI, app only: the server has its own download)
- The key service's address is no longer written to the startup log, and settings files left behind by a crash are removed. (server only: its log and settings)
- **HD DVD:** Title Keys from several sources are combined, and a missing one is refused before the rip starts. Fewer readable packs are lost next to damage. (CLI, app, server)
- **A damaged spot no longer refuses a disc whose key is held,** and a disc too damaged to look up a key for is reported as a read error (E6000), not a missing key. (CLI, app, server)
- **Whole-disc copies** no longer slow to a crawl on a file no key opens. (CLI, app, server)
- The key service is still asked for a disc's other files, and for its forensic keys, after it had no key for one file. (CLI, app, server)
- When a disc has no key and the key service was not asked, the log says why: the key source setting, no usable URL, or too little readable content. (app only: all desktop interfaces)
- **Key database update behind a proxy:** with a proxy set in the server's environment (`HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY`), the update failed, because the download took the key database's own address for the proxy. It now always connects directly. (server only: the CLI and the app already did)

## [1.8.13] — 2026-12-25

### Added

- **TMDB matching on the disc page:** with a TMDB API key set, a disc is looked up when it opens and again after its Name or Year is edited, and the page shows the match with its poster, that there is no sure match, or why TMDB did not answer (key rejected, offline, too many requests). A request TMDB did not answer, for the disc or for a season's episode names, is tried again by itself, after an edit and with a new key. **Search TMDB…** lists up to eight results; using one sets Name, Year and Kind. The rip uses the match shown instead of searching again; it searches for itself, by the same rules, only when there was no answer yet. An automatic match only names files and never changes which titles are ticked. Settings has a switch to look discs up only on request, and a key test. (app only: all desktop interfaces)
- **File names before the rip:** the disc page shows what the ticked titles will be saved as, and each episode title's Notes shows its number and TMDB name. A name already taken in the output folder is only found when the rip starts, which then says what it uses instead. (app only: all desktop interfaces)
- `{year}` in the filename template, from the Year box or the TMDB match; with no year known it drops out together with its brackets. (app only: the desktop's Settings)

### Changed

- **Name and Year name every file:** an edited Name now fills `{title}` in the filename template with "Organize into Movies/TV folders" off too, and for a title that is not an episode inside those folders. It was used only for episodes and folder names, so an edited movie name was ignored. Discs of one set share a title: if a file with that name is already there, the rip names its files after the disc label, as before. (app only: all desktop interfaces)
- **A rip no longer replaces a file by surprise:** with "Overwrite existing files" off, the default, no rip replaces a file or image that is already in the output folder, in any letter case, but numbers its own, `Heat_t1 (2).mkv` or `Heat (2).iso`, with one number for the whole rip; with it on, files named after the disc itself (disc label, a container's own name, `{label}.iso`, the decrypted folder) replace what is there, and only a name made from a TMDB or typed title, episodes included, that is taken gives way to the disc label first. The log says when a name was taken. Track files can be named after the disc's playlist, a name other discs have too, so they are replaced only in an output folder that is named after the disc. Off, track files and decrypted folders get a numbered folder, and the partial file a stopped rip keeps counts too: delete it before you start again to get the plain name. An ISO copy that was stopped, or has unreadable sectors, is continued in place whatever the switch says. An ISO that is being replaced is kept as `Heat.replaced.iso` until the rip ends, and comes back if nothing could be read; without room for both it goes first. One that a crash left behind is named in the log and never deleted. A multi-pass title rip used to overwrite or delete a finished ISO of the same disc in the output folder; it now reads into an image of its own and deletes only that, whatever the switch says; with "Keep ISO" on it may read from a raw ISO of the disc that is already there, or fill in its missing sectors. (app only: all desktop interfaces)
- **Multi-title progress bar remaining time and weighting (#111):** the lower overall progress bar now displays the estimated remaining duration for the full batch alongside elapsed time, and multi-pass rips allocate 94% of overall progress to disc reading and 6% to MKV conversion (2% per episode on a three-episode rip) so the bar matches actual wait time more closely. (app only: all desktop interfaces)
- **Disc and movie view starts at the top (#108):** opening a movie or disc now leaves the title tree scrolled to the very top instead of jumping into the middle of the list where the selected title sits. (app only: all desktop interfaces)

### Fixed

- **Widescreen DVD subtitles:** 1.8.12 took the letterbox subtitle stream on 16:9 titles whose entries all name widescreen stream 0, the usual layout of a disc with one subtitle language, so the subtitles came out misplaced or empty. A disc ripped with 1.8.12 that shows this has to be ripped again. (CLI, app, server)
- **Audio channel count in MKV:** a 5.1 or 7.1 track behind a short stereo bumper was declared as stereo; it now states the count of its main content. The audio itself was complete. (CLI, app, server)
- **Blu-ray track labels** such as "Commentary" follow the clip that carries the track, instead of another playlist's track with the same number. (CLI, app, server)
- **A drive that drops off the bus while a disc is scanned** is reported as a drive error; the scan could finish with titles missing or with the wrong disc type. (CLI, app, server)
- **A USB drive that comes back during a rip** is waited for and found again on Linux, on its own port or by its serial number, and on macOS and Linux another drive of the same model is never read in its place. (CLI, app, server)
- **Pioneer drives in USB-SATA enclosures:** Pioneer Renesas runtime unlock now performs its low-RAM callback pointer writes via dynamically verified 512-byte read-modify-write transfers instead of 4-byte `WRITE BUFFER` writes, so USB-SATA bridges that reject non-512-byte Data-Out transfers no longer hang and disconnect during disc scan. A pointer with no verified 512-byte window around it is still written with 4 bytes. (CLI, app, server)
- **The start screen keeps watching for drives:** a drive connected after launch, or gone for a moment, shows up without a restart even when no drive was listed before, and the list stays live after a file that failed to open. The watch now asks a drive only whether it holds a disc, and lists the drives again when one comes or goes. (app only: all desktop interfaces)
- **Season, Disc and First episode on Linux** show for every Kind except Movie, as on macOS and Windows. With Kind on Auto they were hidden, but a mistyped number in them still refused to start the rip. (app only: Linux GTK interface)
- **Opening a folder:** one the system will not let freemkv read says so with the system's error, instead of "That folder isn't a disc folder", and on Linux a folder or file on a network share that does not answer no longer freezes the window. (app only: all desktop interfaces)
- **Stop while a drive starts up and scans:** a rip that is opening the drive or scanning the disc, before its first title, between titles or to finish an ISO's key, now stops as soon as the drive answers. Stop and "Stop & Quit" had no effect until the scan was over, which can take a minute on a damaged disc. (app only: all desktop interfaces)
- **Errors that name their reason:** the log line of a title that could not be written says that the drive is full or that there is no permission, instead of "Mux failed (E0)"; a decrypted folder that could not be written says why, with the space it needs, instead of a bare code; and a TMDB lookup that got no answer when the rip started is logged with what went wrong, not as "No confident TMDB match". (app only: all desktop interfaces)
- **Disc labels with invisible characters:** a label with characters that hide, or turn round, the text after them no longer puts them into file names and the Name box. A stopped ISO copy under the old name is still continued. (app only: all desktop interfaces)
- Starting a rip of an ISO that needs its disc in a drive no longer freezes the window while a slow drive answers. (app only: all desktop interfaces)
- **Linux startup status line visibility (#110):** the `"freemkv X.Y.Z — ready"` startup message is no longer scrolled past an empty trailing newline or lost on initial map of the log pane. (app only: Linux GTK interface)
- **Linux title-tree vertical connector alignment (#108):** branch connector lines now draw at the expander arrow's exact centre so they stay symmetrically aligned on both 1x and 2x HiDPI displays. (app only: Linux GTK interface)
- **Correcting a disc to a movie as its rip starts:** a Movie correction saved while a TV disc's episode names were still being fetched kept the episode plan, so every episode was filed under the film. The titles are now planned again for the movie. (server only: the drive card's correction)
- When a Library delivery failed while the ISO could not be read either, as when one share holds both, the kept file was taken as made from that ISO without another look, although the ISO could have been replaced meanwhile. Retry now checks the ISO first: unchanged, the file is delivered and stays linked to it; changed, the job asks for a review; still unreadable, it can be retried again. (server only: the Library's delivery)
- **Library remux while the ISO's share does not answer:** an ISO that could not be looked at before the remux, between its outputs or before old files are removed was reported as a changed source, with the advice to start over. The job now fails with the storage error itself and is tried again like any other storage fault, its plan and match kept. (server only: the Library's remux)
- **Stop on a scan started from the dashboard** now ends it while it waits to ask the key service again; it had nothing to cancel, so the request could time out after a minute with the drive still busy. A scan started by inserting the disc already stopped. (server only: the dashboard's Scan)
- **A drive that lost its USB connection while ripping a bus-encrypted disc** is set up again before it is read on: its firmware is unlocked again, or a new session is opened with the host certificate, and the disc is scanned again. The rip used to go on without checking, so the rest of the image could stay bus-encrypted with no error. If the drive cannot be set up again, or another disc is in it, no more is read: the first pass stops, and Resume goes on from what was read. In a retry pass the server tries only if that pass had still recovered something; otherwise, or if it cannot, the retries end and the rip goes on with what it has. (server only: the CLI and the app end the rip when the drive is lost)
- A file the server delivered while its ISO could not be looked at counted as made from any disc filed at that ISO path later, so a Library remux of that disc could replace or remove it. (server only: the Library's links)
- `--default-audio-language` with a value that is not a language now names that option and the value instead of reporting an unknown presentation language. (CLI only: a rip flag)
- Three more log lines use a real singular and plural instead of "(s)". (server only: its log)

## [1.8.12] — 2026-12-18

### Added

- **Default output audio language override:** choose a preferred default audio language for output MKV files in Settings (**Default output audio**), with the `--default-audio-language` CLI flag, or in server settings. Defaults to *Disc default* so the disc's own default audio track is preserved unless you choose a language. (CLI, app, server)
- The computer no longer goes to sleep while a disc is ripping, recovering or remuxing, like HandBrake (#115). Idle sleep only: the display can still turn off. Linux uses logind (`systemd-inhibit`/`elogind-inhibit`), macOS `caffeinate`, Windows the system power request; released as soon as the rip ends, or if freemkv quits. (CLI, app only: the server runs as a container; all platforms)

### Fixed

- **Blu-ray intro track discovery, widescreen DVD subtitles, and default audio track selection:** Blu-ray discs that open with a short studio-logo intro no longer miss audio or subtitle tracks from the main feature; widescreen (16:9) DVDs with non-standard subtitle tables no longer drop subtitle tracks; and commentary or audio-description tracks no longer take over as the default audio track ahead of the main audio. (CLI, app, server)
- **VC-1 Blu-rays play in sync at their full frame rate** (libfreemkv): a VC-1 title ripped to MKV played out of sync and at a very low frame rate (#123). Matroska stores VC-1 in a compatibility mode whose timestamps players read in decode order; freemkv wrote them in display order. They are now written in decode order, as MakeMKV and mkvmerge write them, and remuxing such an MKV reads them back correctly. Seeking in VC-1 also lands on more keyframes. (CLI, app, server)
- **Snap: updating the keydb works after the snap updates (#120).** A snap keeps each version's files in a separate folder (`~/snap/freemkv/<revision>`). The keydb path and output folder were saved with the old version's folder in them, which the app may no longer write to after an update, so "Update keydb" failed with "Permission denied" until a reinstall. Saved paths are now moved to the current version's folder when the app starts; a path you chose outside the snap folder is unchanged. (app only: the snap packages the desktop app)
- **USB drive disconnect recovery, Linux drive detection without `sg`, and Pioneer unlock hardening** (libfreemkv, freemkv-unlock, freemkv-engine): macOS and Linux now detect USB bridge resets and automatically reopen the drive when it reconnects instead of getting stuck; Linux now lists `/dev/sr*` drives even when the kernel `sg` module is not loaded; disconnected drives report as drive/connection errors rather than claiming the disc is dirty or scratched (`E6000`); and Pioneer runtime unlocks are faster and use 512-byte aligned writes for better compatibility with external USB-SATA enclosures. (CLI, app, server)
- **Dual-layer DVD `.DVD` ISO preservation, desktop UI, and server recovery fixes:** ripping a dual-layer DVD to a `.DVD` filename no longer overwrites the image with its layer-break sidecar file; stopping a TV server resume during the final episode preserves staging instead of deleting the ISO; confirming titles on a drive card in Review advances the job; temporary NAS outages during Library delivery stay auto-retryable without losing file ownership; fixed a Linux Settings memory leak, Windows live language switching for disc details, and Movie-mode validation blocking on hidden TV episode fields. (CLI, app, server)
- The locked cookie is 0.18.3, url 2.5.9 and serde_json 1.0.157, for RUSTSEC-2026-0594, -0592, -0649, -0650 and -0659. (CLI, app, server)

### Changed

- Translations are managed on [Weblate](https://hosted.weblate.org/engage/freemkv/); the README shows each language's progress and how to help (#109). (CLI, app, server)

## [1.8.11] — 2026-11-21

### Added

- `--source-names` names each title's file after the title's own source when several titles make several files: `disc_00024.mkv` for `00024.mpls` instead of `disc_t1.mkv`. A title with no source name, or one that shares it with another selected title, keeps `_t<N>`. Contributed by @max-powers-87 (#78). (CLI only: a rip flag)
- Open a disc folder from the desktop app (File > Open Folder…, or the home screen), like the CLI's dir:// source (#105). (app only: all desktop interfaces)

### Changed

- Linux: the disc page puts the title tree first again. Name and Year sit on one line (Season, Disc and First episode join it for a TV disc), Kind, Titles, Audio and Subtitles are four equal choosers in one row that each open below themselves, the tree takes the remaining height, and the output folder, format, Eject and Rip Now share one line under it. The log sits under a draggable divider, short by default; View ▸ Hide log still hides it (#98). (app only: Linux GTK interface)
- Linux: the start screen lists the drives as rows: the drive model, its device and whether it holds a disc, Open (only with a disc), and a menu with Use at startup and Eject. The rows update as discs are inserted or removed (#102, #101). (app only: Linux GTK interface)
- The Titles choice is now Automatic, Longest title, All titles or None, and Kind decides what Automatic takes: the main feature for a Movie, the episodes for a TV series, and the existing main-film-or-episodes guess while Kind is Auto and the disc label does not say. A saved "Main film / episodes", "Main film only" or "Episodes" loads as Automatic (#99). (app only: all desktop interfaces)
- Linux: every chooser opens in a popover directly below its field, at its width, instead of expanding in place. Single-choice fields show radio buttons and multi-choice fields (Audio, Subtitles, languages) show checkboxes. (app only: Linux GTK interface)
- Lower memory use and CPU time across scanning, ripping and muxing: fewer copies and clones of stream data, labels and titles, and release binaries built with thin LTO and one codegen unit. (CLI, app, server)
- English copy: title-case menu items, real singular and plural instead of "(s)", and no space before colons. (CLI, app, server)

### Fixed

- Linux: title-tree branch lines are now centred on the expand/collapse arrows (#97). (app only: Linux GTK interface)
- Linux: restore the native application menu (File/Edit/View/Help submenus) from 1.8.9; dropdown changes from #86 are unchanged (#95). (app only: Linux GTK interface)
- Multi-pass rips of several titles show the title being read on the top progress bar, which reaches 100% and restarts for each title, instead of one bar for the whole read. The bottom bar covers the whole job and counts the disc read as 85% of it, so it stands near a third once the first of three episodes is read. The caption names the phase and the title: "Reading title 2 of 3", then "Writing MKV 1 of 3" (#103). (app only: all desktop interfaces)
- The Titles mode picked in the main window is remembered across restarts as the default selection, like the audio and subtitle picks; the Settings switch now reads "Remember title, audio and subtitle choices" (#99). (app only: all desktop interfaces)
- The start screen notices a disc inserted or removed after launch: each drive's status and the heading update within a couple of seconds, without a restart (#101). (app only: all desktop interfaces)
- The "freemkv X.Y.Z — ready" line shows in the log again after launch; since 1.8.6 the Linux app no longer displayed it (#100). (app only: all desktop interfaces)
- macOS: a progress bar starting the next title drops straight to zero instead of sweeping back from full, the two bars are the same width, and the Name and Season labels are no longer clipped. (app only: macOS interface)
- A page's buttons stay inside the top pane when the log is shown, and the start screen's status no longer repeats its heading. (app only: all desktop interfaces)
- ISO and folder rips log the title's size, or no size when it is unknown, instead of "~0 B". (CLI, app, server)

## [1.8.10] — 2026-11-17

### Added

- CLI audio and subtitle selection accepts one-based track numbers as well as languages, all and none. `freemkv info` labels each class with the matching numbers (#85). (CLI only: numeric flags and info output)

### Fixed

- Linux selection lists consistently expand below their fields with square indicators. File, Edit, View and Help expand within a compact menu panel (#86). (app only: Linux GTK interface)
- Linux title-tree branches connect parents, titles, tracks and chapters consistently, with no empty checkbox space before chapter labels (#87). (app only: Linux GTK interface)
- Separate episode titles sharing an opening or ending with Play All remain available as episode suggestions; language alternatives remain selectable and uncertain suggestions still require review (#88). (CLI, app, server)
- Rebuilding the Linux interface after a language change releases its old tree stylesheet. (app only: Linux GTK interface)

## [1.8.9] — 2026-11-11

### Added

- Titles... dialog on the drive card, the held-rip review and the Library remux row: it lists every title with its flags (play-all, alternate, in the disc's episode roster), and you pick a Movie (one title) or tick TV episodes in order with Season, Disc and First episode, with the `Show S01E01` names previewed. A held rip that waits on its episodes opens a **Confirm episodes** banner with the suggested set pre-ticked, and a Library remux held for confirmation gets a Confirm episodes action. (server only: the web Library UI; the CLI and app have their own pickers)
- The name picker has a Movie / TV toggle with Season, Disc and First episode for typed names, and a Library remux can run under a typed name with no TMDB entry. (server only: the Library's Change match / Change name)
- `freemkv info` prints the layer count's source (`Layers: 2 (drive-reported)` or `(estimated)`) and, for a DVD whose drive reported it, the layer break; the app's detail block names the source on its Capacity line and adds the break. A `disc://` to `iso://` copy of a dual-layer DVD with a known break writes an ImgBurn `.dvd` layer-break file beside the ISO (#81). (CLI, app only: `info` and the `.dvd` file are CLI features and the detail block is the app's; the server rips to MKV and shows no disc detail block)
- A disc details row over the title tree: name (the disc label until edited), year, Auto / Movie / TV series, season, disc and first episode. TV episode naming works without a TMDB key (`Show S01E01 - Name`, with TMDB adding only names, title and year), and Settings has an opt-in "Organize into Movies/TV folders" library layout. (app only: the desktop's disc and naming controls)

### Changed

- One title policy for the server: a whole-disc ISO or single-pass copy never splits or holds, an operator's pick runs exactly its titles in order, and a TV disc whose episodes are not proven holds for **Confirm episodes** with a suggestion instead of ripping a guess. Episodes file as `Show/Season 01/Show S01E01 - Name` under the TV folder, and a disc that is TV only by its label files as TV even with a movie folder set. (server only: the Library's planner and mover)
- Drive names are formatted by freemkv from the drive's vendor, model and firmware, in the same form as before (`E:  HL-DT-ST BD-RE BU40N (rev 1.04)`). (CLI, app, server)
- Settings ▸ Debug dump shows the startup mode and the preferred drive. (app only: the desktop's Settings)

### Fixed

- Library corrections file under the Library folder: with a Library folder set, a Movie correction was refused as "not under the library folder". (server only: the Library's corrections)
- A Movie correction drops a multi-episode pick instead of filing its first episode as the film; the job falls back to the main title. (server only: the Library's corrections)
- A new scan no longer inherits the previous disc's job, identity and correction, so a title pick for the disc in the drive cannot land in the old disc's job; Start over and a stale write keep the operator's title pick. (server only: the drive card)
- A replace remux whose target cannot be examined fails before the mux instead of after hours of work, a slow config share no longer freezes the Library listing and event stream while a match saves, and discarding a kept remux detaches only the file it checked. (server only: the Library's remux queue)
- A web listener that fails to bind, or whose accept thread dies, exits with status 1 so launchd and systemd restart the server; before it exited 0 and stayed down. A lock set that cannot be completed deletes the `<destination>.lock` sidecars it took, and a delivered file later moved away says it is gone and keeps its staged copy. (server only: the server process and delivery)
- A rip admitted just before a stop began no longer registers after the stop and runs unjoined. (server only: the drive card's stop)
- A title with one subtitle track reads "1 sub" in the Library pills and "1 subtitle" in the server's title list, not "1 subs" or "1 subtitles". (server only: the Library UI and title list)
- The Titles dialog keeps focus while you type a Season, Disc or First episode; a movie remux opens instead of hanging on "Loading the titles..."; an invalid number (0, 1.5, 65536) says why and keeps Save disabled instead of saving blank. (server only: the web Titles dialog)
- With "Organize into Movies/TV folders" on, an episode already in the season folder no longer drops every title to the flat destination; choosing Movie or Auto on a disc that is no longer TV leaves Episodes for "Main film only". TV episode names check only the titles this rip writes, so an earlier rip of some episodes no longer drops the names of the rest. (app only: the desktop's naming and Titles chooser)
- A Settings save keeps a startup drive chosen on the ready screen; Close on a Result whose disc already left returns to the ready screen like Done; Show in Folder opens the folder the rip wrote, not a destination changed mid-rip; an older settings write never lands after a newer one; the Linux drive row button reads Open like the other shells, the macOS drive list stays centred and the Windows Kind list stays open. (app only: desktop window controls)
- Uses libfreemkv 1.8.9: DVD key verification no longer accepts a wrong key, a decrypted DVD copy with menu VOBs that carry no crib or unreadable key samples no longer stops, the DTS channel count in MKVs is right (#82), and the drive's reported layer count replaces the estimate (#81). (CLI, app, server)

## [1.8.8] — 2026-11-01

### Fixed

- Video DVDs read at the drive's full speed: freemkv now sends SET STREAMING as well as SET CD SPEED, since many drives ignore the CD command for DVDs and stayed at their slow default. The log shows the read speed the drive reports. (CLI, app, server)
- Decrypted DVD ISO and folder copies descramble every VOB, menus included: `VIDEO_TS.VOB` and each menu VOB are keyed from their own sectors. Before, a copy from a drive could keep `VIDEO_TS.VOB` scrambled, so players needed libdvdcss to open the ISO. (CLI, app, server)

## [1.8.7] — 2026-10-31

### Changed

- Decrypted ISO and folder copies rename the disc's AACS folder to SCAA instead of renaming AACS/Unit_Key_RO.inf to Unit_Key_RO.bak; every AACS file stays exactly as on the disc, and with no AACS folder VLC and other libaacs players no longer treat the copy as encrypted. A copy 1.8.6 renamed gets its folder renamed when it is resumed or run again. When the folder cannot be renamed, the result says the copy keeps its AACS folder. (CLI, app, server)

### Fixed

- Windows: dropdowns no longer close the moment they open (the screen refresh closed them); a pick made in an open Titles or Format list shows straight away; the Settings language list no longer closes while you arrow through it; the drive list keeps your selected drive; and text selected in the log stays selected as new lines arrive. (app only: desktop dropdowns and menus)
- Drives are named the same everywhere: the OS name (drive letter on Windows, /dev/srN on Linux) before the model, on the ready screen, the open log, the preferred startup drive, `freemkv info` and the server. (CLI, app, server)

## [1.8.6] — 2026-10-29

### Changed

- Launch shows the ready screen with your optical drives instead of opening a disc straight away; Settings ▸ At startup can open the loaded disc (only when exactly one drive holds a disc; with several loaded, the ready screen stays) or a preferred drive at launch. (app only: a desktop window setting)
- The default selection for new settings is "Main film / episodes"; a saved "Main film only" is kept. (app only: the desktop selection default)
- A queued or failed 1.8.4/1.8.5 remux job without a recorded source stamp goes to Review after the upgrade; **Remux** it again. Already-staged outputs still deliver. (server only: the Library's remux queue)
- Reboot trusts only the loaded launchd policy; if it cannot be read, Reboot is refused. (server only: the Library's macOS service)

### Added

- Optional private TMDB key and disc-ordered TV episode names. If an episode name is already taken in the output folder, that disc keeps the filename template instead of replacing the file. (app only: the server already names episodes from its own TMDB key)
- An evidence-based film or episodes preset, and batch progress shown only for planned title jobs. (app only: desktop selection and progress)

### Fixed

- Builds with ureq 3.5, whose `NextTimeout` gained per-read and per-write fields; the lockfile now tests 3.5. (CLI, app, server)
- A delivered disc is not ripped again after a long run of failed drive probes once the drive answers again. (server only: the Library's drive poller)
- Eject reports why the drive refused, with its own code, instead of answering as if it had ejected. (server only: the Library's Eject)
- A correction whose new plan fails logs the cause. (server only: the Library's card plan)
- Windows: the ready-screen buttons follow a language change, and "Use at startup" is disabled for the drive already chosen, as on macOS and Linux. (app only: a Windows window)
- Decrypted folder backups keep navigation, menu and protection files, and use the same reader, decryption and recovery as ISO backups; a disc with damaged UDF metadata still backs up with its original names. (CLI, app, server)
- Resumed jobs keep their captured output format, saved whole-disc ISO jobs resume without episode selection, and landing evidence is kept until the output link is durable. (server only: Library resume and delivery)
- MediaTek (LD) drives that answer UNIT ATTENTION while restarting after a firmware upload are read again instead of re-uploaded. (CLI, app, server)
- Decrypted ISO copies rename AACS/Unit_Key_RO.inf after the copy finishes, so a multi-pass or resumed copy never mixes renamed and original directory sectors; an unreadable metadata mirror copy is rebuilt from the main copy. (CLI, app, server)
- When the rename cannot be done, the result says the copy keeps Unit_Key_RO.inf and that VLC may treat it as encrypted. (CLI, app, server)

## [1.8.5] — 2026-10-19

### Fixed

- Server: no failure reads "an unexpected error occurred": every library error shows its own line from the shared catalog, with its code.
- Server: ejecting and re-inserting a disc after a drive fault or a Stop starts it again, as in 1.7.7. A medium change, an operator Eject or a probe the drive does not answer ends the disc's insertion; a probe glitch never re-rips a disc whose rip finished (#75).
- With libfreemkv and freemkv-unlock 1.8.5: a drive that faults is no longer commanded until it wedges, its tray is unlocked whenever the server closes it, and a staged disc image re-scans for its resume mux (#75).
- zip 9, for RUSTSEC-2026-0367, -0368 and -0369, and `inout` off a yanked release.

## [1.8.4] — 2026-10-11

### Breaking / Upgrade notes (1.8.3 → 1.8.4)

- **The Library's files from 1.8.3 load as they are** (server only: the Library's state is the server's): `settings.json`, `library-queue.json` and `library-links.json` are read unchanged. New are `library-matches.json` in the config folder (saved Change match corrections) and a `.delivery.json` journal in a rip's staging folder while it is delivered; new rips stage in `disc-<identity>` folders named by the disc, not by its title.
- **Rips 1.8.3 handed to the mux worker but had not muxed wait in Review** (server only: Review): 1.8.3 recorded no proof of which titles its plan named, so confirm the match once; the rip is then muxed from its saved image without reading the disc again.
- **A delivery 1.8.3 was part-way through finishes** (server only: the mover): outputs 1.8.3 had already moved into the library are left there (not delivered, linked or claimed again) and the rest is delivered; a rip with nothing left to deliver is finished and its staging folder removed. A file 1.8.3 had put in the library without removing its staged copy is filed again as `<name>_2`: delete that duplicate. A staged file under a name the rip does not list holds the rip with nothing moved or deleted: rename or remove it, then choose Retry.
- **1.8.3 captures resume when their recovery map identifies the disc** (server only: staging): a 1.8.3 staging folder that no disc can be matched to, and that nothing else will finish, is kept and named after Clear staging so you can delete it.
- **Links written by 1.8.3 still pair rows but prove nothing about the file** (server only: `library-links.json`): Change match never removes such a file; Remux of its row still replaces the row's MKV as 1.8.3 did.
- **Going back to 1.8.3 loses Library state** (server only: downgrade): 1.8.3 reads the new `library-links.json` as empty and sets it aside the next time it records a link, ignores a queued job's TV or Change match plan, and reads neither delivery journals nor saved matches. Let the remux queue and deliveries finish first. Settings survive: 1.8.3 ignores `presentation_language` (and drops it when it saves), and the 1.8.3 app keeps the new app settings.
- **Reboot library on macOS needs the login service with `KeepAlive`** (server only: the macOS service): the server exits 75 for launchd to start it again, so `KeepAlive` must be true, or conditions that include `SuccessfulExit` false. `macos/install-library-service.sh` sets `KeepAlive` true on a new install and says so when an existing plist would not restart the job.
- **Allow 130 s for the server to stop** (server only: service and container stop): any stop now ends within 116 s. Re-run `macos/install-library-service.sh` to add launchd `ExitTimeOut` 130 to an installed service, then reload it (log out and back in, or `launchctl bootout gui/$(id -u)/io.freemkv.library` then `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/io.freemkv.library.plist`; this stops running work). The Docker example sets `stop_grace_period: 130s`; without compose use `docker run --stop-timeout 130`.
- **Configured staging and output folders must exist** (server only: Library startup): they are no longer created at startup (see Fixed). Create them, or mount the share, yourself; the defaults under the config folder are still created.
- **Builds against libfreemkv 1.8.4 and freemkv-engine 1.8.4** (CLI, app, server): their new title-selection and output-identity interfaces are required, so 1.8.3 and older do not build. With a freemkv-i18n older than 1.8.4 the new messages show in English.
- **A delivery held by a pre-release 1.8.4 build after an SMB remount needs one Retry** (server only: development builds' delivery journals): their journals load as they are; files are now known by size and pinned modification time, which survive a remount.

### Added

- **Linux app: Settings has section headings, the menu is compact, and Ctrl+? lists the shortcuts** (app only: Linux; GNOME conventions): each Settings group has a heading; File, Edit, View and Help are submenus of a seven-row primary menu with every action and accelerator kept; a Keyboard Shortcuts window is built from the same menu layout. Five settings notes are reworded as plain sentences (all apps).
- **The drive card lists a TV disc's episodes** (server only): while a TV disc rips, its card shows the episodes the capture plan will produce ("3 episodes · S01E04–E06") and each one's TMDB name and length, in place of the one title length, and how much of each episode is not read cleanly yet; the "Not read yet" figure counts the episodes instead of "the movie". A title correction lists them again under the new match.
- **Presentation language: rip the version of the movie in your language** (CLI, app, server): `--presentation-language de`, the app's Settings ▸ Selection "Presentation language" and the server's `presentation_language` setting choose, as the main title, the cut in that language when the disc carries the movie as several versions of the first title (most of their content shared, in the same order). Audio languages (`-a de`) choose the same way when none is set; trailers, single episodes, decoy playlists and separate copies are never chosen, and a language the disc doesn't match keeps the first title. A tag that isn't a language is refused where you enter it.
- **Change match: correct what an ISO is, and its library files follow** (server only: the Library's Remux page, `GET /api/library/match`, `POST /api/library/match/remux`): confirm the movie or show (season, disc, first episode) an ISO really is; the server saves the match, remuxes the disc under the corrected names and, once every new file is in place, removes the old files it made from that ISO. A file is removed only while it is exactly as freemkv wrote it, from the disc now at that ISO path; anything else is kept and named in the job's log. Later Remux and Retry of the ISO use the saved match, which is ignored once a different disc is filed at that path.
- **Library remuxes of TV discs file episodes into the TV folder** (server only: Library remux): a disc plans as TV by the same rule as a rip (a confident TMDB TV match, or a label naming a season, with "Rip TV seasons automatically" on) and fans out into `Show (Year)/Season NN/` under the TV folder, or is held as a rip would be. The row shows its episode progress; the old single MKV is left in place. A job fails, to be retried, when TMDB cannot be reached to plan it.
- **Reboot library** (server only: System page, `POST /api/system/reboot`): running work stops at its next safe point (rips within 60 s, other services within 30 s more), then the server starts again and the page reconnects by itself. On Linux and in the container it re-executes itself in place, picking up an upgraded binary; on macOS it exits for launchd to start it again (see Upgrade notes) and is refused when nothing would; on Windows it is refused. Reboots are refused within a minute of a start or of the last request, as the Library has no login.
- **Clear staging** (server only: System page, `POST /api/library/staged/clear`): removes failed rips with their saved images, stopped captures of discs whose identity could not be verified (each insert of such a disc starts a new capture, so they piled up), empty leftover entries, and finished remuxes kept on local staging whose Library job failed. Anything ripping, muxing, in Review, resumable, corrected, not yet delivered or still queued to be copied in is kept, and the page says how many items could not be removed.
- **Title corrections stay with the disc** (server only: the Drives page's Change title and Review): a correction is saved in the disc's staging, kept across interrupted rips and later scans, can set the First episode of a TV disc, and is offered while ripping and after an error too. One that changes what the disc produces is replanned from the captured image; once that image is gone it is refused.

### Changed

- **TV episodes come from the disc's authored episode list** (server only: "Rip TV seasons automatically" and Library remux): a TV disc whose episodes cannot be told apart is held in Review with E9086 and the reason, and the message suggests correcting the match to the movie or turning the setting off (or setting the First episode when the numbering is out of range).
- **Deliveries survive restarts and are retried on a schedule** (server only: the mover): each rip's delivery is journaled, so a crash or reboot finishes it without filing anything twice, and a file found at a destination is adopted only when its first and last 64 KiB match the staged rip. A failed copy is retried after 30 s and 2 min, then held; Needs action rows offer Retry and Retry all, say whether a retry is waiting, running or stopped, and keep their hold across restarts.
- **Each disc stages under its own identity** (server only: staging): a reinserted disc resumes its own capture whatever it is titled; a disc whose identity cannot be read gets a fresh capture each insert.
- **Every MKV of a split disc is linked to its ISO** (server only: the Library's links): each episode of a TV rip is its own Library row paired with the disc's ISO (1.8.3 linked only one MKV with one ISO). Remux on an episode row remuxes only that episode, from the title the TV plan puts at that file, and refuses (pointing to Change match) when no planned title lands there.
- **A remux never overwrites a file freemkv did not make** (server only: Library remux): an existing file at an output path must be the row's own MKV or a file freemkv wrote from that ISO and still unchanged, else the job fails with "already exists and was not made from this ISO" and writes nothing. A replaced file is checked again just before the new one lands. `library-links.json` now records each file's and its ISO's size and modification time for this.
- **An empty library or TV folder is never written into** (server only: Library remux): an unmounted share's empty mount point is refused when a job writes, as it already was when queuing; if a folder is genuinely empty, create any folder in it first.
- **The System page shows storage and folder health in one table** (server only: System page), with a Staging card for kept remuxes and Clear staging.
- **"Stop all" leaves audits paused until you press Resume** (server only: Library audits).
- **The disc report names the unlocker that handled the disc** (CLI, app, server): `freemkv info` and the server's drive log print `Unlocker: <name>` instead of every unlocker with yes or no.
- **Audio and subtitle choices made in the selection bar are remembered for the next disc** (app only: the selection bar and Settings ▸ Selection; the CLI and server take languages from flags and settings): a bar choice now also becomes Settings' audio, subtitle and forced-subtitle languages. To keep 1.8.3's per-disc behaviour, turn off the new "Remember audio and subtitle choices" (on by default).
- **Opening an image checks the titles that will be ripped** (app only: the readiness line after Open): it checks, and looks up keys for, the titles the list ticks for your title mode and languages, such as the German cut or every episode, instead of always the first title, and checks again when a Settings change made while opening changes the ticks.
- **Settings are written in the background** (app only: the desktop Settings and the selection bar): saving, and testing a key-service URL, no longer freeze the window on a slow disk or DNS server. A failed save is retried by pressing OK again; Quit waits up to 2 s for each pending write, and a write that fails then is reported only on standard error.
- **A title reads "Episode" only when the disc's episode list names it** (app only: the title list's Notes): the list no longer guesses "Play all" and "Episode" from overlapping sectors.
- **The start page says whether a disc is in the drive** (app only: the empty window): "Disc inserted — ready to open" or "No disc detected" once the launch check answers.

### Fixed

- **KeyDB update URLs that redirect work** (CLI, app, server): the keydb download followed no redirects, so a link that answers with one (FindVUK's `fv_download.php` answers 302 to its ZIP) failed with E8001: 302. Up to 5 redirects are now followed, each hop checked like the first, never from https to http. The ZIP's `keydb.cfg` was already extracted.
- **TLS library updated for four advisories** (CLI, app, server: online key service and TMDB): the locked rustls is 0.23.46, for RUSTSEC-2026-0346, -0347, -0348 and -0349.
- **Blu-rays rip again on drives whose speed calibration hits a bus fault** (CLI, app, server; libfreemkv and freemkv-unlock): on an LG BU40N (MediaTek) a bus fault during calibration cleared the drive's unlock, and the scan then failed on every disc with "the drive returned a command error"; 1.7.7 ripped the same discs. The unlock is kept when the drive still confirms it, the command after a fault waits for the device to reopen, and a handshake bus fault no longer fails the scan.
- **Logs name the real error** (server only: logs): every error shown as a plain-English line is also logged at warn with its code and full detail (opcode, status, sense).

- **A TV disc's retry passes cover every episode** (server only): the passes after the sweep stopped as soon as the first episode read clean ("muxed title is 100% recovered"), so damage in a later episode went straight to the mux. They now run until every planned episode is clean, or the retries run out.
- **A typed show or movie name gets its poster, year and episode names** (server only: Change title on a drive card): "Use this exact name" saved only the text, so the card stayed blank and episodes were filed without names. When exactly one TMDB title of that type carries the name (and the year, if typed), the correction takes its details; two titles of that name, or none, keep the name as typed.
- **Episodes on a pressing whose play-all trims an episode by a few frames** (libfreemkv): such a disc held every rip as E9086 "no authored episode list"; it now rips its episodes.
- **A share that is not mounted no longer gets folders created on the local disk** (server only: Library startup, rips and Settings): 1.8.3 created the configured staging and output folders at startup, so an unmounted share's rips filled the boot disk or landed hidden under the share. A missing configured staging folder now makes a rip started by inserting a disc wait ("staging folder … is missing — is the share mounted?") and start once it appears; Rip, Resume and Start over are refused with that reason. Saving a new staging folder in Settings creates it, inside a folder that exists and is not empty.
- **A share that drops just before a delivery no longer gets its folders recreated on the local disk** (server only: the mover): title folders are made only below the checked library folder, and only while it is still that folder; otherwise the rip waits in staging and the row says why. A delivery whose title folder disappeared waits instead of recreating it; choose Retry on that row to recreate it if it was removed on purpose. A delivery refused before it starts no longer leaves empty folders behind.
- **The server always exits when told to stop, even with a network share hung** (server only: stop, quit and Reboot library): a thread stuck on a share used to keep the process alive after every service had stopped. Any stop now ends within 116 s, logging what did not stop, with the same exit code; a network share remount no longer starts after a stop request. A thread the kernel holds on a hung SMB mount can still linger until that mount is force-unmounted.
- **A slow network share keeps receiving deliveries** (server only: folder health and the mover): a NAS waking its disks showed as "not responding" and held finished rips for minutes ("an earlier check of this folder never came back"). A folder now counts as not responding only after a check has gone 60 s unanswered; past 5 s it shows as "still checking" and work for it waits; a late answer still counts and clears the warning; and the System page, the Library and the mover go by the same verdict.
- **A library queue file that cannot be read for a moment is no longer replaced** (server only: Library remux queue): 1.8.3 renamed it aside and started empty when a config share answered EIO, ESTALE or EACCES. The read is retried, then the queue holds with the reason and is read again every minute, refusing changes until it loads. Only a file that does not parse is set aside, as `library-queue.json.unreadable` (then `.unreadable.1`, …) so an earlier copy is never overwritten; a damaged `library-links.json` is set aside the same way by a Library remux, while a delivery waits for it to be repaired.
- **A browser that stops reading the live view no longer holds a server thread** (server only: the live-update stream): a write that cannot finish within 60 s ends that stream, on Linux and macOS.
- **The app's Settings window behaves the same on every OS** (app only: the desktop Settings window): on Windows, switching the interface language applies the rest of the form at once and OK with nothing changed no longer reports "Settings saved"; on Linux, a rejected key-service URL is logged as a notice.
- **A keydb update that cannot write its file says where and why** (CLI, app only: the server refreshes its keydb itself): instead of "keydb rejected: E<code>", it names the folder or file and asks to check that it is writable.

## [1.8.3] — 2026-10-08

### Changed

- Add beta Pioneer runtime unlocking through firmware signature discovery while preserving VID retrieval (CLI, app, and server share this drive path). Include release-tooling checks for download links, checksums, and package manifests.

## [1.8.2] — 2026-10-08

### Fixed

- **The Library server image is built against the release's own library versions** (server only: the image build): 1.8.1's image was built from the libraries' development branches and reported the rip library as 1.8.0 (same code).
- **Stop no longer rescans the disc it stopped** (server only: the drive poller belongs to the Library): the disc stays held until it is ejected, the drive is unplugged, or Scan/Rip is pressed.
- **A network share that stops responding no longer hangs Library startup** (server only: Library service startup): the folder is reported as not responding after 5 s and the web UI comes up.
- **A disc error or Stop during key lookup is no longer logged as the key service's final answer** (server only: the key-service retry belongs to the Library), so outage retries are no longer skipped.

### Changed

- **Start reuses the drive, scan and keys from Open** (app only: the server already reuses its session): about 8 s less per drive rip.
- **Key-service retries no longer reread the disc** (server only: the key-service retry belongs to the Library).
- **MKV rips that don't keep the ISO read only the titles they mux** (server only: the staging sweep belongs to the Library), not the whole disc.

## [1.8.1] — 2026-10-07

### Added

- **Connect to Remote Library** in Settings shows local and remote drives together with machine labels, live progress, controls and console logs. An optional return URL connects both UIs; offline Libraries reconnect automatically. Jobs and output paths remain on the owning machine. (server only: Library web UI)

- ARM builds: Windows on ARM gets `freemkv-aarch64-windows-setup.exe` / `freemkv-aarch64-windows.zip` and `freemkv-cli-aarch64-windows.exe`; 64-bit ARM Linux gets `freemkv-arm64.deb`, `freemkv-cli-arm64.deb` and `freemkv-aarch64-linux.AppImage`; 32-bit ARM (Raspberry Pi OS 32-bit) gets `freemkv-cli-armv7-linux` and `freemkv-cli-armhf.deb`; the server image is multi-arch (linux/amd64, linux/arm64, linux/arm/v7) under both `freemkv-library` and `autorip`. Each ships with a `.sha256`. (CLI, app, server)

### Changed

- Local and connected drives share one connection model. Local drives use the live event stream; remote drives poll every three seconds so connected Libraries cannot exhaust browser connections and stall controls. Slow system or review requests no longer delay drive progress. (server only: Drives page)

- Webhooks support custom authentication headers, with masked values in Settings and a Test button for unsaved changes. Existing URL-only webhooks remain supported. (server only: notifications)

- Combine all connected Libraries in shared muxing, moving and title-review panels, with source badges on remote jobs and a source selector in the system log. (server only: Drives page)

- Connected Libraries include the complete Drives-page pipeline: mux/move progress and queues, errors, title reviews and logs, with actions routed to their owner. Brief connection failures have a 15-second grace period before showing offline status. (server only: Library web UI)

- The native macOS Library service installer sets app-level resource limits to prevent default launchd I/O throttling. (server only: macOS service installation)

- File moves show recent transfer speed using the rip estimator’s growing 10–60 second window; move ETA uses that recent rate so a slow start ages out. (server only: Library mover progress)

- Drive warnings wait for repeated probe failures and clear after recovery; the Read / Rip / Finish indicator stays aligned without button styling. macOS drive controls accept stable optical-service IDs, preventing a second drive card when exclusive ripping removes the disk name. (server only: Library polling and web UI)

- macOS: the `.dmg` is no longer built. The app ships as `freemkv-aarch64-macos.zip` / `freemkv-x86_64-macos.zip` (the same ad-hoc-signed `freemkv.app`); it is not notarized, so allow its first launch under System Settings → Privacy & Security → Open Anyway (see [INSTALL.md](INSTALL.md)). (app only: macOS packaging)

## [1.8.0] — 2026-10-05

### Changed

- **An ISO is decrypted unless you ask for raw, on every front end** (CLI, app, server). A multi-pass recovery to an ISO now decrypts as it reads (the app no longer refuses it or asks for 'Keep encrypted (raw)'), and the server's ISO output is delivered decrypted instead of raw, like the CLI's and app's. The server has no raw option, so its ISOs are always decrypted; it acquires the whole disc's keys before the rip and refuses a disc it cannot fully key, as the CLI does.
- **A stopped multi-pass ISO recovery resumes where it stopped** (app only: the server already resumed its rips and the CLI's `--multipass` resumes one pass per run): a decrypting multi-pass rip to an ISO started its sweep over from the beginning after a Stop, and its retry passes could not read encrypted sectors. It now resumes the image and retries with the rip's keys.
- **Output title names** (CLI, app, server): a title ripped from a disc is named by the disc's title (else its volume label) in the container's title field and in `fvi://` provenance; one ripped from an ISO, a folder or a staged image by the disc's title, else its playlist file name (e.g. `00800.mpls`) as before, so an image and its extracted folder name a title alike. Server rips used the playlist file name.
- **TrueHD 7.1 and Atmos tracks are labelled correctly on every rip** (CLI, app, server): live and staged-image rips labelled them 5.1 at 48 kHz from the playlist; they now read the track's own header, as `iso://` rips did.
- **A DVD ripped from a drive to a folder is descrambled** (CLI, app only: the server has no folder output): its title VOBs were written still CSS-scrambled.
- **An encrypted Blu-ray folder can be ripped like its ISO** (CLI, app, server): its keys are looked up and its titles decrypted, instead of the folder being refused as an encrypted copy.
- **`iso:// → iso://` copies the way the app does** (CLI only: the app already copied images this way; the server has no image source): read errors are recorded in a mapfile beside the image and skipped, so a re-run resumes it, and a copy short of some sectors keeps its image and exits 3 like a disc copy, instead of stopping at the first error with no map. The CLI's disc, image and folder copies now run as one engine plan, which also takes the image's lock.
- **Several titles onto one file name write one file per title beside it, from every source** (CLI only: the app and server name each title's file themselves): `-t 3 -t 4 mkv://out.mkv` writes `out_t3.mkv` and `out_t4.mkv` next to `out.mkv` for `disc://`, `iso://` and `dir://` alike. A disc refused it and an image or folder made `out.mkv` a directory.
- `disc:// → null://` (a read test of the whole disc) works on Windows (CLI only: the app and server have no null output).
- The app's multipass rip to MKV now stages only what the mux needs: the disc's file system, its navigation and AACS files, and the chosen titles. On a disc where the location of a bus-encrypted stream file cannot be read, it rips the chosen titles instead of stopping with E6021. "Keep the ISO" still keeps a whole-disc image when one can be made; on such a disc the staged image holds only the chosen titles, so it is deleted after the mux and the result says why. An image staged this way is refused as an ISO or folder source, and for any title it was not staged for (E6022), in the app and the CLI alike; a later `disc:// → iso://` copy to the same path refuses (E6021) until every stream file can be located, then fills in the rest. (app only: the app's staged title rip)
- A disc whose AACS key file (`Unit_Key_RO.inf`) cannot be read now stops `freemkv info` and decrypting rips with error E7031; a `--raw` disc→ISO copy still runs. The app's "Keep encrypted (raw)" whole-disc ISO copy now matches: it also scans past the unreadable key file instead of stopping. "Keep encrypted (raw)" is ignored (with a notice) for a source that is not a disc in the drive, matching the CLI's `--raw` refusal for an image source. A `--raw` disc→ISO copy's mapfile now keeps the disc's resolved AACS keys (or its Volume ID, if unresolved), matching the app's copy. (CLI, app, server)
- A decrypted disc→ISO or image→ISO copy of an AACS disc now stops before the copy with E7032 when an unplayed stream file is encrypted and no held key opens it. E7032 says to rip the titles to MKV or keep an encrypted copy. Every such file is probed at its first unit and up to 32 units across it, and a key must open two probed units before it is used. If no key can be proven (damage), a multi-key copy stops at the file's first encrypted unit with the same E7032. The image→ISO path now reads through the same libfreemkv reader as the GUI and CLI disc→ISO path. It asks the configured key service for a missing key, and creates no output file when it refuses. Ctrl-C while keys are checked, including during a key-service call, now stops the copy before the ISO is created. Before, it was ignored until one batch had been written. An AACS image with titles but no stream folder fails with E6003, naming the folder, instead of E7013. (CLI, app, server)
- **A `disc:// → iso://` copy that recovered SOME but not all of the disc is a SUCCESS again, with its own exit code.** A single-pass copy short of some sectors now exits **3** ("Damaged": kept and usable), not 1 — reversing the 1.6.5 change that made a holed image fail the exit code (see `freemkv help` for the new exit-code table). Both the CLI and the app print the same warning: how much could not be read, and that re-running (`--multipass` in the CLI) may recover more — even after a `--multipass` run, since it only retries once per invocation. NOTHING readable (`freemkv help`'s exit **1**) is still the only case where the ISO is reported unusable; it is kept on disk in both the CLI and the app. The app previously never checked for this at all on a whole-disc ISO copy, so an all-zero image silently reported success — it now reports the same failure the CLI always has. (CLI only: an exit code)
- The app's Single-pass rip mode no longer silently runs multipass recovery when a `--multipass` run's pass count was left typed in the settings; Single-pass now always means one pass, matching the CLI. (app only: an app setting)
- **Separate app and CLI builds on every OS.** Both install the `freemkv` command; install one or the other. The **app** opens its window when run with no arguments and runs the CLI for any command. The **CLI** has no UI libraries (static on Linux) and prints usage when run with no arguments. `freemkv gui` still opens the window in the app. See [INSTALL.md](INSTALL.md). (CLI, app only: packaging; the server ships in its own image)
- CLI binaries are renamed `freemkv-cli-<arch>-<os>` (e.g. `freemkv-cli-x86_64-linux`, `freemkv-cli-x86_64-windows.exe`). The old names are still published for this release only; update download scripts. (CLI only: release asset names)
- Windows app: new per-user installer `freemkv-x86_64-windows-setup.exe` (Start menu entry, adds itself to `PATH`). The portable `.zip` now holds `freemkv.exe` (the window) and `freemkv.com` (so `freemkv` typed in a terminal prints to it). (app only: Windows packaging)
- Linux: the `.deb` is split into `freemkv` (app, `freemkv-amd64.deb`) and `freemkv-cli` (`freemkv-cli-amd64.deb`, no dependencies); each replaces the other. The Flatpak download is now `freemkv-x86_64-linux.flatpak`. (CLI, app only: Linux packaging)
- Homebrew: the cask is now `freemkv` (was `freemkv-app`) and also links the `freemkv` command; the CLI formula is now `freemkv-cli` (was `freemkv`). Existing installs follow the rename. (CLI, app only: Homebrew packaging)
- Versioned duplicate assets are no longer published; every asset has a stable name and a `.sha256`. (CLI, app only: release assets)
- The app's title list shows each title's running time and size in their own right-aligned **Length** and **Size** columns; a title's Description reads `1. 00800.mpls (19 chapters)`. On Windows, whose tree has a single column, they follow the Description in the row's label. (app only: the title list; `freemkv info` and the server's JSON are unchanged)
- The macOS app's Settings save a text field when you press Enter or leave it, without closing the window, as the Linux app's do. Labels too long for their column wrap, dropdowns widen to their longest choice, and a long default destination or keydb path wraps onto more lines beneath its label instead of being cut off. Settings reopened after Cancel show the saved values, not the abandoned edits. (app only: the Settings window)
- The macOS app's progress page for a single-title rip no longer cuts off the top of the Information panel, and its title list keeps the Size column in view. (app only: the macOS window layout)
- The app's title list shows each title's running time and size in their own right-aligned **Length** and **Size** columns; a title's Description reads `1. 00800.mpls (19 chapters)`. On Windows they sit under a column header over the tree, can be resized by dragging its dividers, and read from the right under a right-to-left interface language. (app only: the title list; `freemkv info` and the server's JSON are unchanged)
- The app's Settings keep a text field's edit when you press Enter or leave the field, on Windows as on Linux; a Windows dropdown widens to show its longest choice and its open list shows every choice in full, and the default destination and keydb paths have a full-width field under their label. (app only: the Settings window)

### Added

- The app's title list shows a title's chapters under a collapsed **Chapters** row, named where the disc names them (DVD text data), each with its length. (app only: the title list is the app's)
- `freemkv info` shows a DVD's region from its navigation data; an all-prohibited region mask reads as none. (CLI, app only: the server shows no disc info)
- Linux: a strictly confined Snap of the app and CLI, `freemkv-amd64.snap`, attached to every release. Install it with `snap install --dangerous` and connect `freemkv:optical-write` for drive access; Snap Store publishing follows once the listing is approved. See [INSTALL.md](INSTALL.md). (CLI, app only: Linux packaging)

### Server (replaces autorip)

- **A network share that failed to remount is retried, and nothing is written to the container's own disk meanwhile.** While the share is not mounted, rips, moves and remuxes into it hold or stop with an error. (server only: the share and its rips and moves are the server's)
- **Keys come from the source picked in settings.** AACS Key Source = online asks only the online key service; local uses only the local KEYDB. An autorip `settings.json` loads unchanged, and a stored `http://` Keyserver URL is warned about at startup. (server only: the server's key-source setting)
- The multi-pass recovery (sweep, retry passes, end-of-recovery promotion) runs the engine's passes, the same implementation as the app's and the CLI's; the server keeps its own drive recovery (re-open after a USB bridge crash, a spin-cycle before each retry pass), its device-log lines and its loss gate. (server only: the server's pass loop moved into the engine)
- A staged disc image (a multi-pass rip, a resumed rip, a deferred mux) is muxed through the same image path as the CLI and the app. A mux that fails removes its partial MKV from staging; the ISO and mapfile stay for the retry. (server only: brings the server onto the CLI's and app's image path)
- **The Library's details dialog shows what is in each movie again**, as the retired mkv-audit did: resolution tier and frame size, frame rate, codec and bit depth; HDR (SDR, HDR10, HDR10+, HLG) and Dolby Vision with its profile (e.g. `DV P8 + HDR10`) and light levels; every audio track with its format, channels, lossless or lossy and Atmos, the best track and a warning when a player would start with a worse one, and a flag on a track whose title claims lossless audio its stream does not carry; every subtitle with its format, default and forced flags; an upgrade radar of what a better release of the tier would have (lossless, DV, Atmos, 7.1, UHD); the declared length against the real last frame; and the full header report on demand. Anything the file does not settle reads as unknown, never guessed. A deep audit that finds damage now samples the movie to say where it fails, in which layer, and what to do; a clean one says what it verified. Audits already stored keep their verdicts and deep results: the detail is filled in a few files a minute by a quick read, only while no other audit waits, and the dialog says "Details pending" until then. The Library pages are English only, as before. (server only: the Library is the server's web UI)
- **A network share that drops no longer costs an hour of work, and the Library says what is wrong.** Before a remux or a rip's move starts, its output folder must answer a stat and a create-and-delete within 10 s, on a thread of its own, so a stale or hung share never blocks the server; the folders are also checked every 30 s, with one check per folder in flight at most. While a folder is unhealthy the Library and Remux pages show a banner naming it, the cause in plain words (stale file handle, I/O error, read-only, missing, not responding, permission denied) and the fix (remount the share on the host); new remuxes and moves wait in the queue as "waiting for the output folder" and start on their own once it answers, and running work is never cancelled by a check. A remux stopped by the share (a stale handle, an I/O error, or a timed-out copy, flush or verify) is re-checked once, then retried after 1, 5 and 15 minutes and hourly, for up to 24 hours; a failed verify or an incomplete mux is never retried. A failed remux names the phase it stopped in and the folder at fault, and says the existing MKV is unchanged. The System page lists each folder's health, last good access and last error, and `GET /api/library/folders` serves the same. (server only: the Library, the remux queue and the rip mover)
- **A remux that finished but could not be copied to the share is kept, not thrown away.** When the new MKV has muxed and verified on local staging and only the copy into the output folder (or its flush, check or the final rename) fails, the finished file stays on local staging and the job waits as "Finished locally (N GB) — waiting for the output folder to copy it", with how many copies have failed. A share fault retries it on the same 1, 5, 15 minute and hourly schedule, but a retry only copies, checks and lands the kept file; it never muxes again. A copy that does not match (size or check) is not retried by itself, and a library file that changed meanwhile leaves the kept file alone and says so. The Remux page offers "Retry now" and "Discard staged file" (confirmed in the app's dialog) on such a row, the Library row shows the same note, Stop leaves the kept file offered, and the System page counts the kept files and their size. At startup, debris in the staging folder is removed, kept files older than 7 days or beyond the staging budget (a quarter of the staging disk, at most 500 GB; oldest first) are discarded, and the rest go back in the queue to be copied in. `remux_staged_max_age_days` and `remux_staged_max_gb` in settings.json change those limits (0 = the default). New routes: `POST /api/library/staged/retry` and `POST /api/library/staged/discard` (`{"target": ...}`). (server only: the Library's remux queue)
- The Library's remux with a staging folder (server only: the Library and its remux queue are the server's) now has the engine finish and verify the MKV on local staging and does the copy into the output folder itself: the same `<target>.lock`, 60-second stall limit, flush, size and runtime check of the copy, and atomic landing as before, with the same kept-file, retry and Discard behaviour. The kept file's sidecar is the Library's own format. Startup also removes a job's leftover `<id>.mkv` and `<id>.mkv.lock` from the staging folder, not only its `<id>.mkv.partial`.

## [1.7.7] — 2026-09-26

### Fixed

- Library checkpoints staged delivery writes every 64 MiB to limit queued NFS writes. Stop All reports cancellation in progress; slow remote cleanup runs separately while retaining its artifact lock. Brief connection and detail failures retain cached state quietly, hung polls time out, and reconnecting Libraries refresh their details automatically. (server only)

- Library preserves stale-handle errors from slow probes, write-access checks and capacity checks so its container can recover the NFS mount. Folder health transitions and probe stages are logged for diagnosis. A failed probe no longer permanently blocks later checks. (server only)

- Connected Libraries show one offline warning during connection failures instead of repeating the same error for system and review details. (server only: Drives page)

- Remote drive actions allow time for Stop to drain its worker and return the actual result, instead of reporting a connection failure after five seconds. (server only: connected Libraries)

- Forced PGS subtitles now disappear when their display period ends, instead of remaining until the next subtitle.
- Preserve PGS clear-event timestamps when remuxing, addressing the reproduced issue in #52. A fresh rip is needed to confirm the fix on affected discs.
- Improve audio frame handling and preserve opening audio and MKV timing metadata.
- Keep the Linux desktop interface responsive while opening and scanning sources.
- The app's preferred audio, subtitle and forced-subtitle language pickers name each language in the interface language (e.g. "Deutsch, Englisch" under German), as do their summaries; the stored ISO codes are unchanged. The interface-language dropdown's Auto entry, the keydb status line, the keydb-update and update-check messages, and the progress caption's chapter and track words are translated too. (app only)

### Linux packages

- Add a native `.deb` containing the desktop app and CLI for Ubuntu 24.04 and Linux Mint 22.
- Publish direct `.flatpak` downloads on GitHub Releases, independently of Flathub acceptance.
- Add installation instructions and download links for both formats.

### Quality and maintenance

- Expand subtitle regression tests and add FFmpeg checks for subtitle clearing, audio/video content and timing.
- Add media known-answer tests and Linux/macOS/Windows output comparisons.

## [1.7.6] — 2026-09-26

### Added

- **Linux desktop app (BETA).** A native GTK4 + libadwaita GUI at feature parity with the macOS and Windows apps: source picker (drive, file, folder), title/track tree, format and output choices, rip/cancel/eject, progress page, log pane, Settings, reveal output, hamburger menu. Every decision is made by the shared `ui` core, so it is the same product on all three OSes (issue #56). Flatpak manifest (`org.freemkv.FreeMKV`) and AppImage workflow included; the Flathub submission follows the release.
- **Rip-finished desktop notification** on all three OSes: Notification Center on macOS, a toast on Windows, the XDG portal plus an in-window toast on Linux. Clicking it reveals the output. Controlled by the new "Notify when a rip finishes" setting (default on, upgrade-safe).

### Changed

- **One menu definition for every shell.** macOS, Windows and Linux build their menus from `ui::menu_layout()`; a contract test pins that every user-driveable `Cmd` appears in it.
- **Linux paths follow XDG.** Settings and state live under `$XDG_DATA_HOME/freemkv`; the default output folder is your Videos folder as xdg-user-dirs records it (moved or localized folders are honoured). Relative XDG values are ignored, per the spec.
- The info panel's MKB line reads `MKB v<n>`; the disc type line already says whether it is UHD.

### Fixed

- `freemkv info disc://` no longer rejects `--log-level N`, and `--log-file` given without a path no longer swallows the next option.
- The GUI no longer warns that "MP4 can't hold MPEG-2" when an earlier MP4 choice does not apply to the current disc.
- `info --share` now says why the disc structure could not be captured instead of silently omitting it.
- The log pane on macOS and Windows appends new lines instead of redrawing the whole log every tick, so long rips no longer slow the window down.
- ISO-to-ISO decrypt declares its content extents (#55).
- AppImage tooling is pinned and checksum-verified (the GTK plugin's old download URL no longer existed).
- The release now stamps the real date into the AppStream metadata.

## [1.7.5] — 2026-09-23

### Changed

- freemkv-unlock mirrors the freemkv-firmware 0.9.0 ABI: the drive's `Ake` (`0x06`) and `Bus` (`0x07`) feature levers are retired into a single `Encryption` (`0x06`) lever, so the firmware unlock recipe sets one flag instead of two. Drives on firmware 0.9.0 need this; older firmware is unaffected.

## [1.7.4] — 2026-09-21
### Added

- `info … --share` now bundles non-secret AACS diagnostics (disc hash, AACS version, VID-availability) alongside the disc structure, so a keydb "no key" report carries enough to triage the lookup without shipping the disc (#46).

### Fixed

- keydb fetch uses ureq 3.4.2 with a restored rolling-idle body timeout, so a slow-but-progressing download is no longer killed by an absolute deadline.

### Maintenance

- OpenSSF Scorecard / REUSE / MSRV badges; CI moved to the central reusable workflows.

## [1.7.3] — 2026-09-19

### Added

- `info --share`: capture a shareable, context-aware diagnostic profile for bug reports. On a drive it bundles the drive profile plus, when media is present, the disc's **structure metadata** (BDMV `index.bdmv`/`MovieObject.bdmv`/`PLAYLIST`/`CLIPINF`/`BDJO`/`META`, DVD `VIDEO_TS/*.IFO`); on an ISO or `dir://` it captures just the disc structure. No audio/video essence and no AACS keys are included, so a reporter can reproduce a title-selection issue (e.g. issue #45) without shipping the full ISO. Release builds prompt `[Y/n]` before anything leaves the machine; `--mask` redacts identifiers. See the [Sharing a profile](https://freemkv.org/docs/troubleshooting/#sharing-a-profile---share) guide.

### Fixed

- Multi-angle UHD title selection (via libfreemkv 1.7.3): the MPLS STN table of a multi-angle first PlayItem is now parsed at the correct offset, so autorip/CLI no longer pick the wrong (or no) main feature on affected seamless-branch UHD discs (issue #45).

## [1.7.2] — UNRELEASED

### Changed

- Unified release with freemkv-unlock 1.7.2 (firmware ABI v2). No functional changes to this crate.

## [1.7.1] — UNRELEASED

### Changed

- Version aligned to 1.7.1 for the unified release (LibreDrive unlock fix in freemkv-unlock 1.7.1); no user-facing changes.

## [1.7.0] — 2026-09-02

### Changed

- Version aligned to 1.7.0 for the unified release. Internal CI/lint hardening (stable build + clippy, cargo-deny dependency-audit gate, audience-based comment-guard); no user-facing changes.

## [1.6.14] — 2026-08-31

### Changed

- Version aligned to 1.6.14 for the unified release.

## [1.6.13] — 2026-08-28

### Added

- `info --share` collects a few additional drive-buffer responses on supported drives.

## [1.6.12] — 2026-08-27

### Fixed

- macOS: the disc no longer unmounts mid-rip with error E1000 — freemkv now holds a DiskArbitration claim for the whole rip so the OS can't remount the disc out from under the read.
- A drive whose media state changes mid-rip (remount, disc swap, bus reset) now reacquires and re-verifies the disc instead of skipping the affected sectors as if they were damage.

### Changed

- Internal comment and documentation cleanup.

## [1.6.11] — 2026-08-26

### Changed

- Version aligned to 1.6.11 for the unified release, driven by the libfreemkv
  main-feature selection improvements (main-feature selection now follows the
  disc's own navigation instead of guessing by title size, so it no longer
  picks a decoy over the real feature) and the autorip mux-quarantine fix (a
  stuck disc no longer gets stuck retrying mux forever; see the libfreemkv and
  autorip 1.6.11 notes).

### Added

- Website and Discord links, and a coverage badge.
- Substantially expanded unit-test coverage.

## [1.6.10] — 2026-08-23

### Changed

- Version aligned to 1.6.10 for the unified release. No functional changes to
  this crate; the release was driven by libfreemkv (TrueHD/MLP audio now resyncs
  to the next major-sync access unit after a source transport-stream
  discontinuity, instead of splicing post-gap audio mid-stream — fixing
  decoder-choking seams on discs whose stream carries a continuity-counter gap;
  see the libfreemkv 1.6.10 notes).

## [1.6.9] — 2026-08-22

### Changed

- Version aligned to 1.6.9 for the unified release. No functional changes to
  this crate; the release was driven by autorip (automatic per-episode TV
  ripping — each episode named `S{NN}E{MM}`, with TMDB runtime-aligned episode
  numbering across multi-disc seasons — a Manual Rename option, and a unified
  per-disc staging state file — see the autorip 1.6.9 notes).

## [1.6.8] — 2026-08-21

### Changed

- Version aligned to 1.6.8 for the unified release. No functional changes to
  this crate; the release was driven by autorip (webhooks now fire per pipeline
  stage — Rip / Mux / Move — with the Rip hook firing the moment the drive is
  free again, plus a Ripper-tab activity-banner fix so it also shows during
  moves — see the autorip 1.6.8 notes).

## [1.6.7] — 2026-08-21

### Changed

- Version aligned to 1.6.7 for the unified release. No functional changes to
  this crate; the release was driven by autorip (per-webhook event selection,
  a progress bar per moved artifact, and move-queue / webhook-error fixes —
  see the autorip 1.6.7 notes).

## [1.6.6] — 2026-08-20

### Changed

- Version aligned to 1.6.6 for the unified release. No functional changes
  to this crate; the release was driven by autorip (webhooks may now target
  private/LAN addresses — see the autorip 1.6.6 notes).

## [1.6.5] — 2026-08-20

### Fixed

- **A re-mux that silently dropped data reported a clean "Written to …".** An
  mkv→mkv re-mux that lost bytes counted the loss nowhere the user could see,
  so a job that dropped several megabytes rendered as a successful write with a
  zero exit code. The whole outcome is now graded, the CLI and GUI share one
  loss-reporting path, a partial recovery is reported even without
  `--multipass`, and the exit code follows the verdict.

- **A rip that could not be confirmed written to disk showed the raw text
  `error.E9056`.** The two codes that warn a write-back was never confirmed
  reached the terminal as their literal dotted path — in front of someone
  deciding whether it was safe to delete the source disc — because eleven
  library error codes had no message. All eleven now carry a sentence in every
  one of the 29 locales, and the fixture that guards them is derived from the
  library's own source instead of a hand-copied list that kept going stale.

- **A rip whose worker crashed could report itself as finished.** A panic
  poisoned the shared status lock, and the default status was "completed", so a
  crashed rip could surface as a clean success. Every poisoned read now recovers
  the real value instead of defaulting.

- **The CLI and GUI could freeze mid-rip after an earlier hiccup.** A poisoned
  log lock was treated as an error at several sites: the progress bar could
  stop, later log lines were silently dropped, a cancel after an earlier panic
  re-crashed while naming the partial file it had just preserved, and the GUI's
  "Update keydb now" button could stay disabled for the life of the process.
  All of these paths now recover the buffer and keep going.

- **`freemkv info mkv://Movie.mkv` printed its labels in English in every
  language.** The `File:`/`Duration:`/`Streams:` lines, the `--share` consent
  prompt and its thank-you and refusal lines, and desktop rip-failure messages
  were hard-coded English while `info disc://` was fully localized. They are all
  routed through the catalog now, so the tool answers in one language. A missing
  translation also no longer renders as its own dotted key path.

- **`-t all` on a disc whose scan failed quietly ripped only the first title and
  exited 0.** A failed up-front scan fell through to a single-title catch-all
  that ripped title 1 and reported success. It now prints an error and stops.

- **A value-taking flag could swallow the token after it.** `freemkv --log-file
  --raw disc://` set the log path to `--raw`, consumed the flag, and silently
  wrote a *decrypted* image; `freemkv --log-file disc:// mkv://out.mkv` ate the
  source URL as the log path; and `--log-file` with no path at all wrote no log
  and ran the rip in silence. Both flag parsers now share one predicate, refuse
  a following flag or a `scheme://` URL as the value, and report the mistake
  instead of swallowing it.

- **Dragging a disc onto the Windows window during a rip could discard the rip
  in progress.** An error out of the drop handler unwound past the
  "rip still running" guard and exited. The handler now logs and swallows the
  failure, and the reveal-in-Explorer failure is logged rather than dropped.

- **On Windows, File > Exit skipped the "rip still running" check.** The two
  quit paths disagreed — File > Exit bypassed the running-rip confirmation, the
  cancel signal, and the drain. There is one quit decision now, matching the
  macOS build.

- **A decrypted folder's destination was shown with a Windows backslash** while
  an image showed a forward slash on the same panel. Only the displayed string
  changed; the real extraction path is unchanged.

- **The desktop app's diagnostic log grew without bound.** It appended forever
  and was limited only by how long Verbose/Debug was left on. It is now started
  over once it passes roughly 8 MB, across sessions.

### Added

- **`--help` now lists every URL scheme the tool accepts.** It listed 7 of the
  16 the pipeline handles; `mp4://` and `dir://` (read and write) and the
  write-only sinks (`demux://`, `video://`, `audio://`, `sub://`,
  `chapters://`, `json://`, `fvi://`) were discoverable only from the README.
  The `--language` flag is now documented in both `--help` and the README.

- **`--language auto` follows the environment locale** instead of failing with
  "locale 'auto' not found". It now defers to the environment, matching the
  desktop app.

### Security

- **A crafted drive-profile prompt could submit your drive profile on a bare
  Enter.** The `info disc:// --share` submit prompt draws its text from a
  machine-controlled catalog, and the old parser treated a bare Enter as "yes",
  so a prompt phrased to look like a default-no `[j/N]` could POST the profile
  (including the drive serial, unless `--mask`) to a public tracker. Consent now
  requires an explicit affirmative; a bare Enter and end-of-input both decline.

- **A failed settings write could leave a plaintext token behind in a temp
  file.** The temporary file is now cleaned up on a write failure instead of
  being left on disk.

## [1.6.4] — 2026-08-15

### Fixed

- **On a few Blu-ray/UHD titles the sound ran on for about half a minute after
  the picture had ended.** For single-clip titles freemkv trimmed the picture
  to the playlist's end mark but not the sound, so a fade authored past the last
  frame was copied through — the file declared one running time but carried up
  to ~36 seconds more sound than picture (measured on `The Bourne Supremacy`:
  picture ends at 1:48:26, sound ran to 1:49:02). Single-clip titles are now
  trimmed to their marks like multi-clip titles already were; a title with no
  extra material past its marks is unchanged.

- **Opening a disc left the title list scrolled to the bottom.** On Windows,
  a freshly scanned disc opened every title so the tracks were visible
  without a click — and each one scrolled its newly revealed tracks into
  view, so the list finished parked on the last title of the disc. On a
  97-title Blu-ray that meant the first thing you saw was the tail end of
  the extras, with the film you came for somewhere far above. The list now
  opens on the title that is actually ticked, which under the default "Main
  film only" is the film, and under "All titles" is the top of the list.

- **Unticking a track under one title could leave it ripping under another.**
  Blu-ray playlists of the same feature routinely share track IDs, and the
  stream selection was applied as one union across every title — so unticking a
  commentary under one title still wrote it to another that shared the ID.
  Selection is now applied per title.

- **A damaged-disc recovery could write the wrong film under the right name.**
  The multi-pass path recovers the disc to an image and re-scans it; the
  selected titles were re-addressed by position, so if the damage dropped a
  playlist every later title number pointed at a different film. Titles are now
  re-resolved by identity (playlist name and duration); a title that is
  genuinely gone is a named error, not a silent substitution reported as
  success.

- **`freemkv iso://Disc.iso iso://Disc.iso` destroyed the source.** The natural
  way to ask for an in-place decrypt truncated the only copy before reading it.
  Source and destination are now compared by canonical path and refused if they
  are the same file — the guard the GUI already had. The same path also aborted
  every AACS image decrypt for lack of a key map; it now builds the resolved key
  map the way the engine does.

- **A video-only title's checkbox showed, and toggled, backwards**, and the
  key-database download could hang forever on a mirror that answered and then
  trickled bytes (the ureq 2→3 port had dropped the body-read timeout, and the
  GUI's "Update keydb now" stayed disabled for the life of the process). Both
  are fixed; the download bound is now rolling, so a slow-but-progressing link
  still finishes.

- **A fresh install could not rip from a drive or an ISO at all.** The shipped
  Multi-pass default collided with the engine's "multipass implies raw"
  refusal, so a first rip failed before reading a sector. The staged recovery
  image is now raw (which it always was physically) and decrypted at mux time;
  the one impossible combination is refused up front, naming both ways out. A
  cancelled or failed mux no longer deletes the multi-hour recovery behind it.

- **The launch probe no longer freezes the window.** Drive enumeration, the
  SCSI scan and key resolution ran synchronously at every startup, freezing the
  first paint until the drive answered — or for the full timeout on a drive that
  never does. The probe now runs off the UI thread through the same seam a
  running rip uses.

- **The last disc-derived strings printed to the terminal and GUI are now
  sanitised.** Playlist names and language codes are raw disc bytes — enough for
  a terminal-reset escape — and had been missed in both the CLI error renderers
  and the GUI rows. A decrypt ending with bytes still pending is also no longer
  reported as a clean write.

## [1.6.3] — 2026-08-10

### Added

- **freemkv installs with Homebrew on macOS and Linux.**

  ```sh
  brew install freemkv/tap/freemkv             # command line
  brew install --cask freemkv/tap/freemkv-app  # desktop app
  ```

  This is now the easiest way in on a Mac, and it sidesteps the security
  prompt entirely. Anything downloaded in a browser is marked by macOS as
  quarantined, and because freemkv is not notarized by Apple, the first
  launch is refused with "Apple could not verify freemkv is free of
  malware". macOS 15 removed the old right-click → Open shortcut, so the
  only way through is System Settings → Privacy & Security → Open Anyway —
  once per download. Homebrew fetches differently and is never marked that
  way, so there is nothing to click through.

  The `.dmg` is still there for anyone who prefers it, and the download page
  now explains the prompt properly instead of giving instructions that no
  longer work.

### Fixed

- **Asking for forced subtitles in one language could tick several others.**
  On a disc carrying forced subtitles in French, German, Spanish and
  Portuguese but none in English, asking for English forced subtitles ticked
  all four. Forced subtitles appear on screen by themselves during playback,
  so this put unwanted text over the picture. A forced-subtitle preference
  that matches nothing on the disc now keeps nothing — a film with no forced
  subtitles is normal, four unasked-for languages are not. Leaving the box
  empty still keeps every forced track, as before.
- **The log can be shown and hidden while a rip is running.** It was locked
  for the duration, so the only moments you could change your mind were
  before starting and after finishing — never while there was anything to
  watch.
- **Hiding the log no longer leaves a blank band across the window.** The
  space it occupied was still reserved, so the title list and the info panel
  stayed short instead of filling the window. (macOS.)
- **"Whole disc → ISO image" works on a disc image.** Decrypting an image to
  an image is something the command line has done since 1.6.1, but the app
  refused it and suggested a different output. It now runs, and refuses only
  if the result would overwrite the file being read.

### Changed

- **The preferred-language settings are now pick-lists.** Audio, subtitle and
  forced-subtitle preferences were free text, which meant knowing that a
  German track is tagged `deu` — not `ger` or `de` — and a typo looked
  exactly like a disc with no German on it. Choose languages by name from a
  list instead. Existing settings keep working.
- **Housekeeping only — ripping, reading and writing are untouched.** The HTTP
  client used to download a key database moved to its current release, an
  archive-handling crate followed, and a macOS dependency that was named but
  never used directly was removed. Duplicated crates in the application's build
  dropped from sixteen to six, so a single copy of each is compiled where two
  were before.
- **Every release is now checked on Linux, macOS and Windows before it is
  published.** The full command-line suite and a real disc rip run on all three,
  and the resulting files are compared byte for byte between them.

### Security

- **The key-database download pins its connection to addresses it has already
  checked, and a test now proves it.** That protection was already in place and
  is unchanged; what was missing was anything that would notice if it stopped
  working, since the existing checks never opened a connection.

## [1.6.2] — 2026-08-08

### Added

- **Track languages can be chosen once instead of on every disc.** Settings now
  takes preferred audio languages, preferred subtitle languages, and — separately
  — the languages to keep forced subtitles for, so "German and Spanish audio,
  German subtitles, forced only if English" is a thing you set once. Each is a
  set, not an order: asking for two languages keeps both. A disc that has none of
  them falls back to what it selected before, so it never rips silent. The
  preference decides what starts ticked and nothing more — every choice is still
  visible and can be changed per disc.

### Fixed

- **A stray moment of sound at the end of an HD-DVD title, and a click at every
  chapter break on a DVD.** Where a title is stitched from segments, a few
  frames of sound arriving just before or just after the picture that marks the
  join were timed against the wrong segment — placing one trailing frame hours
  past the end of an HD-DVD title, and squeezing about half a second of sound
  into an instant at each of a DVD's eight chapter breaks. Sound is now timed
  against the segment it belongs to. Blu-ray was never affected.

All notable changes to `freemkv` (the CLI and the desktop app — one binary,
two shells over `freemkv-engine`) are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.0.0/), and the project
follows semantic versioning.

## [1.6.1] — 2026-08-07

### Added

- **`iso://` is a destination for any image source, not just a drive.**
  `freemkv iso://In.iso iso://Out.iso` decrypts an existing image. `--raw` and
  `--multipass` are drive operations and now say so: they require a `disc://`
  source as well as an `iso://` destination, so a meaningless combination fails
  with a message naming the reason instead of being quietly accepted.
- **`dir://` is a source as well as a destination.** An extracted `VIDEO_TS` or
  `BDMV` folder can be read anywhere an image can — `dir://Movie/ mkv://Movie.mkv`,
  or to any other destination — and the desktop shells accept a dropped folder.

### Fixed

- **The Windows `.zip` contained the console CLI instead of the desktop app.**
  Extracting it and double-clicking opened a console window that printed usage
  and closed. The windowed build was there all along; only the packaging step
  left it out. Release verification now fails if the console binary turns up in
  that zip.
- **Blu-ray titles built from several clips ran minutes long, with sound
  drifting ahead of picture.** One title declared 2h11m and contained 2h13m; the
  worst ran 13 minutes long. Fixed in `libfreemkv` — see its changelog. Titles
  made of a single clip, DVDs and HD-DVDs were never affected.
- **A decrypted DVD image could lose most of its title list** — a disc
  enumerating 38 titles produced an image enumerating 10, silently. Fixed in
  `libfreemkv`.
- **Chapter marks and durations on NTSC DVDs ran about 0.1% short.** Fixed in
  `libfreemkv`.

## [1.6.0] — 2026-08-03

### Fixed

- **A UTF-8 BOM in `gui-settings.json` silently discarded every setting.** Any
  parse failure fell back to defaults with no log line and no notice, and the
  next save overwrote the file — so a user's key service, token, output folder
  and keydb path vanished and the app looked freshly installed. Windows
  PowerShell and Notepad both write UTF-8 with a BOM by default, so hand-editing
  the file to paste a token was enough to trigger it. The BOM is now stripped,
  an unparseable file is reported rather than swallowed, and the original is
  preserved as `gui-settings.json.bad` before anything can overwrite it.
- Key-service outages now surface as their own errors rather than as
  "no decryption key for this disc" (`E7028`/`E7029`/`E7030`).

### Added

- **Per-track-kind export in the desktop picker.** "Selected titles → video /
  audio / subtitle tracks only", matching the CLI's `video://`, `audio://` and
  `sub://` sinks. The GUI is meant to mirror the CLI's output surface per
  source kind; these three were the gap.

### Added

- **One `freemkv` binary, two shells.** The CLI and the desktop app are now the
  same crate over the shared `freemkv-engine`. A CLI-style invocation (any
  arguments, or a bare launch from a terminal) runs the command line — behaviour
  identical to the previous `freemkv` CLI, byte for byte. A windowed launch (a
  `.app` double-click, or `freemkv gui`) opens the desktop app.
- **freemkv for Mac — a native desktop app.** Open a disc or a disc image, tick
  the titles and tracks you want, press Rip. Runs the same `freemkv-engine` as
  the CLI, so it inherits the same recovery, decryption, and mux behaviour.
  - Ships as a `.dmg` per architecture (Apple Silicon and Intel).
  - Reads every source the CLI does — `iso://`, `mkv://`, `m2ts://`, `mp4://` —
    by file picker or Finder drag-and-drop.
  - Per-title and per-track selection with tri-state rollup, an output-format
    picker that follows the source kind, live progress with engine-derived
    speed and ETA, and a copyable log.
  - Key state is reported from the resolution trace, so the app names the
    source that actually unlocked the disc (`keydb` or `online`) instead of
    guessing from the disc's key-origin tag.
  - The Windows app is in development. All decision-making lives in a
    platform-neutral core, so the Windows shell renders the same model and
    reuses the same tests.
- **Audio / subtitle stream selection: `-a` / `-s`.** Choose which language
  tracks land in the output instead of always keeping every audio and subtitle
  stream. Each flag takes `all`, `none`, or a comma-separated language list —
  names or ISO codes, mixed freely and case-insensitively (`-a English,spa`,
  `-s eng`). Default (flag absent) is `all` — bit-for-bit the previous output.
  A language that matches no stream lists the disc's actual languages and fails
  the rip (a typo shouldn't silently ship the wrong file).
- **True multipass disc recovery in the desktop app.** With Multi-pass selected
  in Settings → Recovery, a disc rip recovers the disc to an intermediate image
  through the engine's shared sweep/patch recovery loop (the same strategy
  `autorip` uses — passes to convergence, abort after too many lost seconds),
  then muxes your titles from the recovered image. "**Whole disc → ISO image**"
  output writes that recovered image directly. Single-pass rips are unchanged.
- **The desktop app speaks 29 languages.** The interface is localized into
  every shipped locale (English, German, Spanish + Latin-American Spanish,
  French, Italian, Dutch, Portuguese + Brazilian Portuguese, Polish, Russian,
  Ukrainian, Czech, Slovak, Swedish, Danish, Norwegian, Finnish, Romanian,
  Hungarian, Greek, Turkish, Catalan, Japanese, Korean, Simplified & Traditional
  Chinese, Indonesian, Vietnamese), each natively reviewed. "Auto" follows the
  macOS system language; a live in-app switch takes effect without a restart.
  Regional variants resolve correctly (`pt-BR` ≠ `pt`, Simplified ≠ Traditional).

### Changed — BREAKING

- **`-t` now defaults to the MAIN TITLE only, not all titles.** With no `-t`
  flag, obfuscated discs with 50+ near-equal-length playlists turned a 40 GB
  disc into ~200 GB of near-duplicate MKVs. It now rips title 1 only.
  **Migration:** add `-t all` to restore the old all-titles default. `-t N`
  (repeatable, 1-based) is unchanged; `-t 0` is still invalid.

### Changed

- Internal: the CLI runs on **`freemkv-engine`** — the multi-title rip loop,
  disc→ISO recovery (`copy` / `CopyOptions`, the sweep/patch strategy), and a
  single shared `SpeedEstimator` for progress speed + ETA. It muxes through
  `libfreemkv::mux_stream`, brings drives up through `DiscSession`, scans ISOs
  through `scan_iso`, and resolves AACS keys through the library. No
  user-visible change; fewer places for the front-ends to drift.
- Internal: **one implementation, two shells — no duplication.** Every piece of
  orchestration the CLI and desktop app both need now lives once in
  `freemkv-engine`: the optical-drive bring-up (`open_scan_resolve`), the mux
  scaffolding (`mux_title` / `mux_title_session`, so the desktop app's live-drive
  rip gets speed + ETA), decrypted-folder extraction (`extract_tree`), AACS
  key-source ordering (`key_sources` / `won_source`), and — the big one — the
  multipass recovery **strategy** (`plan_passes`, scope-aware convergence,
  promotion, abort-on-lost, and the `multipass_rip` loop). `autorip`'s proven
  recovery core was moved down verbatim, guarded by characterization tests that
  prove its behaviour is byte-identical; its hardware-specific touch-points
  (transport-crash retry, tray un-wedge) stay in the `autorip` shell.

### Fixed

- **Fail fast on a disc with no decryption key.** A multi-title rip (`-t all`)
  against an AACS disc with no usable key used to print the "no key" error once
  per title. It now stops after the first failure with one clear error.
- **Ctrl-C is a full stop.** Interrupting a multi-title rip previously cancelled
  only the title in progress and moved on. Ctrl-C now stops the whole rip
  immediately; the mapfile/staging is preserved, so re-running resumes.
- **`stdio://` no longer corrupts the piped stream.** Ripping to `stdio://`
  (e.g. `freemkv disc:// stdio:// | …`) used to prepend the banner and
  "opening…" lines to stdout — the same channel carrying the byte stream — so
  the consumer received a corrupted stream. All human-facing text now goes to
  stderr when the destination is `stdio://`; stdout is pure stream data.
- **Title/stream selection on a file source fails loud.** `-t`, `-a`, and `-s`
  only apply to a source that is scanned into a title list (`disc://` /
  `iso://`). Given a stream/file source (`mkv://`, `m2ts://`, `network://`,
  `stdio://`) they were silently ignored. They now error up front with clear
  guidance instead of producing output that quietly kept every track.

### Testing

- **`tests/cli-integration.sh` — a self-contained CLI acceptance test.**
  Builds the binary, generates its own Blu-ray-legal media with ffmpeg
  (H.264 + two AC-3 tracks), and verifies every file-reachable function with
  ffprobe/ffmpeg: version/help, `info` (and its error/exit-code contract),
  remux (streams, languages, and duration preserved, output fully decodes),
  `null://`, `stdio://` (pure-wire-data guard + a freemkv round-trip), the
  selection and `--raw`/`--multipass` gates, and — with `FMKV_ISO_DIR` set —
  read-only `info` on real ISOs. Run it before a release.

### Known limitations

- The desktop app is **not notarized**, so the first launch needs
  right-click → Open.
