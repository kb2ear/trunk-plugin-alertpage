# AlertPage

A [Trunk Recorder Pro](https://github.com/TrunkRecorder/trunk-recorder-pro) plugin that uploads
recorded calls to [AlertPage](https://alertpage.net), as its Trunk Recorder `upload.sh`
(`"uploadScript": "upload.sh <system>"`) does.

Needs Trunk Recorder Pro 0.6.0 or later (plugin SDK 0.22.0).

For each recorded call it sends AlertPage's `file.php`, as one multipart `POST`:

| Field | |
|---|---|
| `userfile[]` | The call's M4A, as `<call>.m4a` (`audio/mp4`); the WAV, as `<call>.wav`, when the recorder has no M4A encoder |
| `userfile[]` | The call's JSON, as `<call>.json` (`application/json`) |
| `apikey` | The system's AlertPage API key |
| `system` | The system's AlertPage name |
| `filename_only` | `<call>`: the call's file name without its folder or extension |

## Settings

For the plugin (Setup > **Plugins** > **AlertPage**):

| Setting | Default | |
|---|---|---|
| **Upload address** (`url`) | `https://signal.alertpage.net/file.php` | Where calls go |

For each system (its card, under **Plugins** > **AlertPage**):

| Setting | |
|---|---|
| **AlertPage system** (`system`) | The system's name at AlertPage (`ap-nj-...`): what `upload.sh` was given in `uploadScript` |
| **API key** (`apiKey`) | The system's AlertPage API key (`upload.sh`'s `apikey`) |
| **Talkgroups** | All, only some, or all but some |

A system with neither set isn't uploaded. A system can also set its own **Upload address**.

On a system with several sites, each site can have an AlertPage system and API key of its own, in
its row on the system's card: in Trunk Recorder each site was a system with its own `upload.sh`
line. A call goes to the AlertPage system of each site that heard it that has its own, and to the
system's once when a site without its own heard it.

AlertPage's `file.php` turns any character other than letters, digits, `-` and `_` in a system
name into `_` before it looks the name up, so such a name could never match: the plugin says so
at start instead.

## How it runs

- Calls upload on two threads for each upload address, and the plugin's card shows the queue,
  results and AlertPage's status.
- `file.php` answers 200 whatever happened, so its words say how it went: **Call imported
  successfully.** is sent; **Bad API Key** fails at once (a wrong key, or a system name AlertPage
  doesn't know); **Could not open the system file.**, a server error or no answer is tried again
  after 10 s, 1 min, 5 min and 15 min. Calls still waiting at shutdown are kept and sent at the
  next start.
- Calls with no audio (kept by **Keep calls with no audio**, or encrypted) are skipped.

## Moving from upload.sh

For each system with `"uploadScript": "upload.sh ap-nj-example"`, put `ap-nj-example` in the
system's **AlertPage system**, and the `apikey` from that `upload.sh` in **API key**.

## Building

    cargo build --release
    ./target/release/alertpage --describe
    trunk-pro plugin run ./target/release/alertpage <calls folder> --settings examples/settings.json --limit 3

To check a real `file.php` with a test call (and a wrong key, which must fail):

    ALERTPAGE_URL=https://signal.alertpage.net/file.php ALERTPAGE_SYSTEM=ap-nj-example ALERTPAGE_KEY=... \
        cargo test live -- --ignored --nocapture

## License

MIT
