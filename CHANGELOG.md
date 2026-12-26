# Changelog

## [0.5.0]

- **Needs Trunk Recorder Pro 0.8.0 or later** (plugin SDK 0.26.1). An older recorder shows it as
  needing a newer Trunk Recorder Pro and won't start it: keep 0.4.1 on those nodes.
- **Calls waiting to upload aren't lost when the recorder stops or restarts mid-upload.** The plugin
  saves them, the one being uploaded too, before it's ended, and sends them at the next start. A
  huge `Retry-After` from AlertPage no longer stops its uploads.
- **Keep this name and key as typed** and the RadioReference system and site ids fold under
  **More** on a system's settings (Trunk Recorder Pro 0.8.1 and later).

## [0.4.1]

- **Uploads 8 calls at once** (2 before). AlertPage takes about 5 seconds to answer each upload,
  so a busy system could bring calls faster than 2 at a time sent them, and they queued: on a
  busy county system they arrived about 8 minutes late. upload.sh sent each call as it came.

## [0.4.0]

- **AlertPage can rename a feed or give it a new key, and the plugin follows** with no one
  changing its settings. Every active feed is checked twice a day, and at once when AlertPage
  refuses its key; a call refused because the feed changed is sent again with the new name and
  key, so none is lost. The log says what changed.
- **A name and key typed in are adopted:** at start the plugin hands them over to AlertPage (if
  they're a feed it has), so they follow changes as a registered feed does. A system's new
  **Keep this name and key as typed** setting keeps them as typed. A site's own name and key are
  used as typed.
- A registered feed no longer stops being checked once active.

## [0.3.1]

- Built on plugin SDK 0.23.0, for Trunk Recorder Pro 0.7.0. Nothing changes in what it uploads or
  how; it still runs on 0.6.x.

## [0.3.0]

- **A revoked feed stops uploading.** When AlertPage refuses a registered feed's key, the plugin
  asks how the feed stands (at most once every 10 minutes). If AlertPage revoked it, the log says
  so with its reason, and the system's calls are skipped as *AlertPage revoked this feed* without
  being sent. A feed AlertPage has no record of any more is treated the same way. Untick
  **Register** and tick it again to ask anew.
- Unticking **Register** forgets the feed even when no other system is left to upload (the
  plugin can't start then, but ticking it again now asks anew instead of finding the old feed).

## [0.2.1]

- **Calls from a system that lists no sites now upload** when they name a site anyway (a
  conventional system's calls can): they were skipped as "none of the sites that heard it has an
  AlertPage system", for a system named by hand and a registered feed alike. With no sites listed,
  none can be one the plugin is switched off for, so such a call goes with the system's settings.
- Says when a registered feed is approved but not active yet, at start and on its skipped calls.

## [0.2.0]

- **Register a system with AlertPage.** A system with no AlertPage system name can tick
  **Register with AlertPage** and give its state, county or area and RadioReference ids; the
  plugin's new **Contact name** and **Contact email** go with the request. The plugin asks
  AlertPage for a feed, keeps the request and the feed's key in its data folder, checks every
  10 minutes, and uploads as the feed AlertPage names once it's active. Until then its calls are
  skipped as *waiting for AlertPage to approve this feed*; a declined feed says why.
- **AlertPage system** is no longer marked required on a system's card (a registering system
  leaves it empty). Settings from 0.1.0 carry over unchanged.

## [0.1.0]

- First release: uploads each recorded call to AlertPage as its Trunk Recorder upload script did:
  the M4A (the WAV when the recorder has no M4A encoder) and the call's JSON.
- One API key for the plugin, which a system can replace with its own, and a site of a multi-site
  system with its own again. Each system has its AlertPage system name (`ex-nj-…`); a site can
  have its own.
- The upload address is fixed: no setting shows or changes it, and nothing the card or log shows
  repeats the server's address or its replies.
- Talkgroup filter per system. Calls with no audio are skipped.
- A refused key fails at once; AlertPage's own trouble and a server that's down are retried (after
  10 s, 1 min, 5 min and 15 min), and calls waiting at shutdown are kept for the next start.
