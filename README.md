# AlertPage

A [Trunk Recorder Pro](https://github.com/TrunkRecorder/trunk-recorder-pro) plugin that uploads
recorded calls to [AlertPage](https://alertpage.net), as AlertPage's Trunk Recorder upload script
did: each call's audio (M4A; WAV when the recorder has no M4A encoder) and its JSON.

Needs Trunk Recorder Pro 0.8.0 or later (built on plugin SDK 0.26.1). On an older recorder, use 0.4.1.

## Settings

For the plugin (Setup > **Plugins** > **AlertPage**):

| Setting | |
|---|---|
| **API key** (`apiKey`) | The AlertPage API key for every system and site that doesn't set its own |
| **Contact name**, **Contact email** | For systems that register with AlertPage: who AlertPage gets in touch with about them |

For each system (its card, under **Plugins** > **AlertPage**):

| Setting | |
|---|---|
| **AlertPage system** (`system`) | The system's name at AlertPage, like `ex-nj-county` or `ex-oh-county` |
| **API key** (`apiKey`) | This system's own key. Empty: the plugin's |
| **Keep this name and key as typed** (`keepMine`) | Off: AlertPage keeps the name and key up to date by itself (below) |
| **Talkgroups** | All, only some, or all but some |

A system without an AlertPage system name isn't uploaded, unless it registers (below).

On a system with several sites, each site can have its own **AlertPage system** and **API key**
in its row on the system's card; empty ones are the system's (in Trunk Recorder each site was a
system of its own). A call goes to the AlertPage system of each site that heard it that has its
own, and to the system's once when a site without its own heard it.

A system name can only have letters, digits, `-` and `_`: AlertPage could never match another.

The upload address is fixed in the plugin: no setting shows or changes it.

## Registering a system with AlertPage

A system with no AlertPage system yet can ask AlertPage for one: tick **Register with AlertPage**
on its card and leave **AlertPage system** empty, give its **State** (`NJ`) and **County or
area**, and, if it has them, its **RadioReference system** and **site**. The plugin's **Contact
name** and **Contact email** go with the request.

1. The plugin asks AlertPage for a feed at once, and keeps the request and its key in its data
   folder (only its account can read the file).
2. AlertPage reviews the request, and names the feed when it approves it.
3. The plugin checks every 10 minutes. Once AlertPage says the feed is active, its calls upload
   as that feed with that key: nothing to fill in.

Until then its calls are skipped, and the card's **Why skipped** says *waiting for AlertPage to
approve this feed*. The log says when it's approved and when it's active. If AlertPage declines
it, the log says why, and the plugin stops asking; untick **Register** and tick it again to ask
anew. Giving the system an **AlertPage system** name yourself always wins over registering.

Sites of a multi-site system can still set their own **AlertPage system** and **API key**; the
others upload as the registered feed.

AlertPage can also revoke a feed it approved. The next upload is refused, so the plugin asks
how its feed stands, learns it's revoked, and stops uploading that system: the log says so (with
AlertPage's reason), and the card's **Why skipped** says *AlertPage revoked this feed*. A refused
upload for any other reason fails as usual, and the plugin asks at most once every 10 minutes.
Untick **Register** and tick it again to ask for a new feed.

## Changes from AlertPage

AlertPage can rename a feed or give it a new key, and the plugin follows without anyone touching
its settings:

- **A registered feed** follows by itself.
- **A name and key typed in** are handed over to AlertPage when the plugin starts ("adopted"), if
  they're a feed AlertPage has; the log says *AlertPage keeps ex-nj-… up to date from now on*. Tick
  **Keep this name and key as typed** to keep them exactly as typed instead. A site's own name and
  key are always used as typed.

The plugin checks each such feed twice a day. When AlertPage refuses a feed's key, it asks at
once, and if the feed was renamed or given a new key, it sends the same call again with them: no
call is lost. The log says *AlertPage renamed the feed ex-nj-… to ex-nj-…* (or *gave the feed …
a new key*), and the settings still show what was typed. Changing the name or key typed in
hands the new ones over in their place.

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
