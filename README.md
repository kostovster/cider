<h1 align="center">cider</h1>

<p align="center"><b>Your music, movies and TV shows in one self-hosted program.</b><br>
It finds them on torrent sites, Usenet and Soulseek, checks what arrives, and keeps the library in order.</p>

<p align="center">
<a href="https://github.com/kostovster/cider/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/kostovster/cider/actions/workflows/ci.yml/badge.svg?branch=main"></a>
<a href="https://github.com/kostovster/cider/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/kostovster/cider"></a>
<a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-blue"></a>
</p>

<p align="center"><img src=".github/media/artist.webp" alt="An artist's page: five albums with their covers, three complete, one missing a single track" width="900"></p>

cider looks after large music libraries first, and movies and TV shows with the same care. Point it at the folders you already have and it works out what is in them. Tell it what is missing and it searches your sources, sends the download to your download program, checks the files that come back, and files them under the right name. Your household gets its own page to ask for a movie or a show.

It is one program with one web address and one database, in an 80 MB Docker image.

## See it work

**An untidy music folder becomes a library.** cider reads the folders where they lie, matches them to albums by name, tags and track list, and asks you only about the ones it cannot place.

<p align="center"><img src=".github/media/adopt.webp" alt="A library scan: progress runs, artists fill the list, a few folders wait for review" width="900"></p>

**A missing album arrives.** One search asks all your available music sources, ranks the results together, and the album page shows when it is complete.

<p align="center"><img src=".github/media/find.webp" alt="Searching a missing album, picking a result, the download running, the album complete" width="900"></p>

**Someone at home asks for a movie.** They use their own page on their phone; you approve it, or let it through automatically.

<p align="center"><img src=".github/media/request.webp" alt="A household member asks for a movie on the phone, the admin approves it, and the download shows on the same phone" width="300">&nbsp;&nbsp;&nbsp;&nbsp;<img src=".github/media/phone-album.webp" alt="An album's page on the phone, every track available" width="300"></p>

<sub>Recorded with a demo library: artists who publish under Creative Commons licenses or as free downloads, open movies and public-domain films. Waiting times are cut.</sub>

## What makes it different

### Built for big music libraries

- **It takes over what you have.** Folders are matched to albums and recorded where they are. Files are moved, renamed or retagged only where cider cleans up duplicate copies, unless you switch on "Tidy up music folders": then each scan also gives your albums the folders and song names a new download gets, and cider lists what would change before you switch it on. A second switch, "Write names into songs", has cider write the album, artist, numbers, year and MusicBrainz ids it knows into your songs, so that Plex or Jellyfin files them right. When a folder's name is unclear, cider compares the files with the track lists of the candidate albums, and files the folder on its own only if every readable file has its place.
- **It finishes albums song by song.** If you hold part of an album and the whole one cannot be found, cider searches for each missing song and downloads just that file, even out of a compilation or another edition, then tags and names it as part of your album.
- **It measures what it downloads.** A file that arrives as track 4 but is more than 10 seconds off every length known for track 4 is refused.
- **It recognizes duplicates by their content.** Recording ids, lengths, the audio data and, where doubt remains, an acoustic fingerprint made on your own machine decide whether two files are the same recording. The better one stays. When cider cannot tell, it keeps both.
- **It works out which edition you own.** The scan compares your files with up to three editions, so a deluxe edition can be listed as one, and its bonus tracks do not make the album look incomplete.

### Torrents, Usenet and Soulseek in one search

- Any torrent indexer (a search service for torrent sites) that offers a torznab address, any Usenet indexer that offers a newznab address, Soulseek through [slskd](https://github.com/slskd/slskd), and a few built-in sources, the [Internet Archive](https://archive.org) among them.
- Each result goes to the program that can take it: torrents to qBittorrent, Usenet posts to SABnzbd or NZBGet, Soulseek folders to slskd.
- From Soulseek, cider takes a folder only if it holds every track it wants, in a quality you allow. If the other side delivers only part of it, the songs that arrived are kept and the rest is looked for elsewhere.
- When an album is only in an artist's discography torrent, or an episode only in a season pack, just the files you need are downloaded, as long as the torrent or post lists them.

### Movies and TV without babysitting

- A download that fails, disappears or makes no progress for an hour is given up, and cider looks for another copy. A release that failed or got stuck is blocked for 14 days.
- cider checks a release's name before taking it: trailers, films with another name, releases carrying another film's IMDb id, disc images and 3D copies are refused. Until a movie is out digitally or on disc, cinema recordings are passed over.
- Seasons are searched as packs or as single episodes, whichever fits what you already have.
- When a movie is not downloading, its page says why in plain words and when the next search runs.

### Subtitles where there are none

- cider can make the subtitles your movies and episodes lack, in English, Spanish, German and Bulgarian. It takes the English from the video, or from an English subtitle file beside it, and has it translated; if there is no text, it can go by the spoken words.
- Two models do the work, one that translates and one that listens, on a server you name: your own at home, or a hosted one ([what you need](#subtitles)). It is off until you switch it on.
- Subtitles you already have are never changed or written over. cider's own lie beside the video as `Movie (2020).cider.es.srt`, so you always see which are whose, and Plex shows them like any other. We have not tried them in Jellyfin.
- They are good enough to follow a movie, not the work of a professional. Judged strictly, line by line and without knowing whose they were, about 12 lines in 100 of two episodes in Bulgarian had a mistake; of the official subtitles, 3 to 4 did.

### Made for a household

- Family and friends get their own request page with their own login. They see what is trending, ask for a movie, a show or single seasons, and follow the request until it can be watched.
- After an import it asks Plex, Jellyfin or both to refresh the matching library.
- With Plex, it can clear out what has been watched, and only what enough of the people you choose have watched: with two people both must have seen it, with more at least half and never fewer than two. It is off until you switch it on, and starts by only showing what it would delete.

### Simple to run, careful by default

- Set up in the browser in five guided steps, with no configuration file.
- Made for the phone as much as for the desktop, light and dark.
- Always behind a login. Keys and passwords are stored encrypted and never shown again. Every server address is checked when cider connects to it, and your home network is out of reach until you allow it.
- For programmers: an API with a [machine-readable description](docs/openapi.snapshot.json), and [CloudEvents](https://cloudevents.io) webhooks, which are set up through the API.

<table>
<tr>
<td width="50%"><img src=".github/media/movie.webp" alt="A movie's page saying why it is not downloading yet"></td>
<td width="50%"><img src=".github/media/music.webp" alt="The music library: artists with their status and album counts"></td>
</tr>
</table>

## cider or the \*arr stack?

Sonarr, Radarr, Lidarr, Prowlarr and Seerr are five good programs that each do one job. cider does their work in one program, and it was built around music first.

| | cider | The \*arr stack |
|---|---|---|
| **To run and set up** | One program, one database, one place for settings | Five programs, each with its own database and settings |
| **Soulseek** | Searched beside torrents and Usenet, through slskd | Not in Lidarr itself: through [community plugins](https://wiki.servarr.com/lidarr/plugins) or a separate script |
| **A few songs missing from an album** | Searched one by one | Lidarr [works by whole albums](https://wiki.servarr.com/lidarr/concepts) |
| **An untidy music library** | Matched by names, tags and track lists; the rest waits for your decision | Lidarr asks you to [sort and tag it first](https://wiki.servarr.com/lidarr/importing-existing-library) |
| **Duplicate music files** | Recognized by content, the better copy stays | No automatic clean-up described in Lidarr's documentation |
| **A stalled torrent** | Replaced on its own | Usually an extra program, such as [Cleanuparr](https://github.com/Cleanuparr/Cleanuparr) |
| **Clearing out what was watched** | Built in, with Plex | An extra program, such as [Maintainerr](https://github.com/Maintainerr/Maintainerr) |

**The \*arr stack is the better choice** if you need hundreds of ready-made trackers (Prowlarr has over 500, cider needs a torznab address for all but a few), your own scoring rules for releases, separate 4K and 1080p libraries, import lists, ready-made chat notifications, or a large community that has met your problem before. You can also combine them: cider takes the trackers in your Prowlarr as torznab indexers.

<sub>Compared with the documentation of those projects in December 2026. If something has changed, please open an issue.</sub>

## Good to know before you start

- **cider does not keep seeding.** Once everything it fetched a torrent for is in your library, it removes the torrent and its files from qBittorrent. If your tracker has ratio rules, cider is not for that tracker.
- **The library scan deletes duplicates for good.** Where it finds two copies of the same track, movie or episode, it keeps the better one and deletes the other, with no trash folder. Make a backup or a snapshot before you add your folders.
- It downloads and plays nothing itself: you need at least one of the download programs above, and Plex, Jellyfin or another player to enjoy the result.
- **It replaces movies and episodes with better copies.** While "Allow upgrades" is on in a quality profile, cider searches once a day for a better copy of each movie and episode below the quality you set there, and deletes the file it replaces. Switch it off to keep your files as they are. An episode you hold as an AVI, WMV, TS, M2TS or MOV file is left alone, because cider cannot read how long it is, and so is a movie in such a file whose runtime cider does not know. For music there is no such search.
- **It deletes the subtitles it made when their video goes,** without asking: when the movie or episode is deleted, replaced by a better copy or gone from the folder. A text timed for one file does not fit another, and cider makes it again. It knows its own by their name alone, such as `Movie (2020).cider.es.srt`: one you corrected by hand goes too, unless you rename it, for example to `Movie (2020).es.srt`. Any other subtitle file stays, and takes the new name when a better copy comes.
- Music can be FLAC, ALAC, WAV, MP3, AAC, Ogg Vorbis or Opus. Album and track information comes from [MusicBrainz](https://musicbrainz.org). The first scan of a large library takes its time, since MusicBrainz answers one question a second.
- Household requests are for movies and TV shows, not for music.

You decide what you search for and download. Please respect the law where you live and the people who make what you love.

## Get started

You need Docker on a 64-bit Intel or AMD machine, one download program (qBittorrent 5.0 or later, SABnzbd, NZBGet, or slskd 0.26 or later), at least one site or indexer to search, and a free [TMDB API key](https://www.themoviedb.org/settings/api) for movies and TV.

Create a `docker-compose.yml`:

```yaml
services:
  cider:
    image: ghcr.io/kostovster/cider:latest
    user: "1000:1000" # the owner of your media folder (see `id -u` and `id -g`)
    command: ["--host", "0.0.0.0", "--data-dir", "/data"]
    ports:
      - "8080:8080"
    volumes:
      - ./data:/data
      - /path/to/media:/media # holds your downloads AND your library
    restart: on-failure:5
    stop_grace_period: 75s
```

```bash
mkdir -p ./data
sudo chown -R 1000:1000 ./data # the same user as in the file
docker compose up -d
docker compose logs cider 2>&1 | grep bootstrap_token
```

Open `http://<your server>:8080`, create your account with the token from the log, and follow the guided setup. Four things to get right:

1. If your download program or media server runs at home, cider asks once to allow your home network. For a program on the same server, enter the server's network address, not `localhost`.
2. Add your TMDB key for movies and TV and a contact email for music in the first step. Each library stays off until its entry is there.
3. Keep the finished downloads and the library under **one** mount, as above, and on one disk. Then most imports are instant and take no extra space. cider checks each folder when you add it.
4. If your download program sees its downloads under another path than cider, enter both under **Path mappings** in its settings.

[`docker-compose.example.yml`](docker-compose.example.yml) explains every line, including what to set behind a reverse proxy. Without that setting, the login cookie is not marked https-only, and a few wrong passwords from one person can briefly lock everyone out.

### Subtitles

Only if you want cider to make them. You need a server that runs the models; cider brings everything else in its Docker image. Then switch on "Make subtitles" in Settings, Library, tick the languages, enter the address and the names of the models, and press Test: it shows one short sentence in each language you ticked. Then press Save. Test waits 25 seconds; if the server is still loading the model by then, press it again.

**The server.** Any server that speaks OpenAI's interface can be entered: a list of its models (`/models`), an answer in a given form (`/chat/completions` with a JSON schema) and, for listening, lines with their times (`/audio/transcriptions`). Both models stand behind one address, which usually ends in `/v1`. This is the one we tested; others may work, but we have not tried them:

| | Model | Program | On the graphics card |
|---|---|---|---|
| Translating model | TranslateGemma 27B, in a 4-bit form (a 15 GB file) | [llama.cpp](https://github.com/ggml-org/llama.cpp) | 16.5 GB |
| Listening model | Whisper large-v3 | [whisper.cpp](https://github.com/ggml-org/whisper.cpp) | about 4 GB |

[llama-swap](https://github.com/mostlygeek/llama-swap) puts the two behind one address and loads the one that is asked for. In cider the fields then read, for example, `http://192.168.1.10:8086/v1`, `translategemma-27b` and `whisper-large-v3`: the names are the ones your server gives them. Without a listening model, cider skips the titles that have no English text.

What to set on the server:

- **Temperature 0.** cider sends none, since some hosted services refuse it.
- **Four requests at once**, if it can. cider sends up to four, and with llama.cpp that was three times as fast as one after the other; a server that takes one answers them in turn.
- **Enough room for the text.** A piece to translate is about 1,500 tokens long and its answer up to 3,400; the question what happens in a long stretch of a movie takes about 11,000 with its answer.
- **For TranslateGemma, the plain Gemma chat template.** The one inside the model takes only one fixed form of request.

**What it costs.** On the server above, an hour of film takes 10 to 25 minutes in the first language and 6 to 12 in each further one: the more is said, the longer. cider goes through the library by itself, one title at a time, the newest first, so a large library takes days. On the disk a subtitle is a small text file, well under 1 MB.

**What is sent where.** For each title it translates, cider sends the whole dialogue to the address you enter, with the title, its short description and the names of its characters; for a title without English text it sends the sound first, one short piece after the other, each an MP3 of under two minutes and under 1 MB; a piece in which the model gets stuck or leaves something out goes again in smaller ones. Of the four titles we measured, 1.3 to 2 times the sound went out in all. With a server of your own nothing of it leaves your house; with a hosted one, that company gets it. The characters come from TMDB, which cider asks for each title, because a translation needs to know whether a man or a woman speaks.

**What it cannot do.** It reads MKV, MP4, M4V and MOV files, translates from English only, and makes no other languages than these four. It sees a subtitle file of yours only when the name says the language, as in `Movie (2020).en.srt`; beside a plain `Movie (2020).srt` it makes its own. A subtitle track made of pictures, as on a Blu-ray, counts as a subtitle, but cider cannot translate from it.

### Back up and upgrade

Stop cider and back up the whole data folder: beside the database it holds the keys that unlock your stored passwords. To upgrade, read [`CHANGELOG.md`](CHANGELOG.md) from your version up, then:

```bash
docker compose pull cider
docker compose up -d cider
```

## For developers

One Rust program (`ciderd`) with a React interface compiled into it and a SQLite database. To build it you need [Rust](https://rustup.rs) (`rust-toolchain.toml` names the version), a C compiler, and Node.js 22.13 or later with corepack.

```bash
git clone https://github.com/kostovster/cider.git
cd cider

# The web interface first: the program embeds web/dist.
corepack enable
(cd web && pnpm install --frozen-lockfile && pnpm build)

cargo build --release -p ciderd --features web-embedded
mkdir -p ./data
./target/release/ciderd --data-dir ./data
```

It then listens on `http://127.0.0.1:8080`. `docker build -t cider .` builds the image with nothing but Docker installed. Only for subtitles, a cider without Docker needs `ffmpeg` and `ffprobe` on the machine, beside `ciderd` or on the PATH; the image brings its own, built from source. [`examples/`](examples) holds a config file, a systemd unit, and nginx and Cloudflare Tunnel configurations.

How the code is organized, how to check a change and what a pull request needs: see [CONTRIBUTING.md](CONTRIBUTING.md). Report a security problem privately, as [SECURITY.md](SECURITY.md) says.

## License

Copyright (C) 2026 Ivan Kostov

cider is free software under the [GNU General Public License, version 3](LICENSE). It comes with no warranty.

The Docker image also holds two programs of the [FFmpeg](https://ffmpeg.org) project, `ffmpeg` and `ffprobe`, under the GNU Lesser General Public License, version 2.1 or later. They contain [LAME](https://lame.sourceforge.io), under the GNU Library General Public License, version 2 or later, and [zlib](https://zlib.net), under the zlib license. Their license texts lie in the image under `/usr/share/licenses`, and their source code is attached to each [release](https://github.com/kostovster/cider/releases).

Film and TV information comes from [TMDB](https://www.themoviedb.org), music information from [MusicBrainz](https://musicbrainz.org), covers from the [Cover Art Archive](https://coverartarchive.org), and artist pictures and biographies from Wikidata, Wikimedia Commons and Wikipedia. This product uses the TMDB API but is not endorsed or certified by TMDB.

In the pictures: the [portrait of Jonathan Coulton](https://commons.wikimedia.org/wiki/File:Jonathan_Coulton_13_November_2009.jpg) is by Vivan Jayant ([CC BY 2.0](https://creativecommons.org/licenses/by/2.0/)), and his biography is from [Wikipedia](https://en.wikipedia.org/wiki/Jonathan_Coulton) ([CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)).
