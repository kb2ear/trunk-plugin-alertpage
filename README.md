# AlertPage

A [Trunk Recorder Pro](https://github.com/TrunkRecorder/trunk-recorder-pro) plugin that uploads
recorded calls to [AlertPage](https://alertpage.net), as AlertPage's Trunk Recorder upload script
did: each call's audio (M4A; WAV when the recorder has no M4A encoder) and its JSON.

Needs Trunk Recorder Pro 0.6.0 or later (plugin SDK 0.22.0).

## Settings

For the plugin (Setup > **Plugins** > **AlertPage**):

| Setting | |
|---|---|
| **API key** (`apiKey`) | The AlertPage API key for every system and site that doesn't set its own |

For each system (its card, under **Plugins** > **AlertPage**):

| Setting | |
|---|---|
| **AlertPage system** (`system`) | The system's name at AlertPage, like `ex-nj-county` or `ex-oh-county` |
| **API key** (`apiKey`) | This system's own key. Empty: the plugin's |
| **Talkgroups** | All, only some, or all but some |

A system without an AlertPage system name isn't uploaded.

On a system with several sites, each site can have its own **AlertPage system** and **API key**
in its row on the system's card; empty ones are the system's (in Trunk Recorder each site was a
system of its own). A call goes to the AlertPage system of each site that heard it that has its
own, and to the system's once when a site without its own heard it.

A system name can only have letters, digits, `-` and `_`: AlertPage could never match another.

The upload address is fixed in the plugin: no setting shows or changes it.

## How it runs

- Calls upload on two threads, and the plugin's card shows the queue, results and AlertPage's
  status.
- A refused key or unknown system fails at once. AlertPage's own trouble, a server error or no
  answer is tried again after 10 s, 1 min, 5 min and 15 min, and calls still waiting at shutdown
  are sent at the next start.
- What the card and log show never repeats the server's address or its replies: only what they
  mean.
- Calls with no audio (kept by **Keep calls with no audio**, or encrypted) are skipped.

## Building

    cargo build --release
    ./target/release/alertpage --describe
    cargo test

`cargo test live -- --ignored --nocapture` uploads a test call to a real server, with
`ALERTPAGE_URL`, `ALERTPAGE_SYSTEM` and `ALERTPAGE_KEY` set (tests only: a release build always
uses AlertPage's address).

## License

MIT
