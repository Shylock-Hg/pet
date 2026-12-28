# Alert protocol

The pet exposes a deliberately small HTTP/1.1 interface. It is designed for
local tools, editor hooks, build scripts, and other programs on the same
machine. By default it listens only on `127.0.0.1:47831`.

## Security model

- The listener is loopback-only unless `--listen` is changed.
- If `PET_API_TOKEN` / `--token` is set, every route except `/health` requires
  either `Authorization: Bearer <token>` or `X-Pet-Token: <token>`.
- CORS headers are emitted by default (`PET_CORS=0` or `--no-cors` disables
  them). Use a token when accepting requests from browser pages.
- Request bodies are limited to 64 KiB, headers to 16 KiB, and each connection
  has a 5 second read/write timeout.

## Creating an alert

```http
POST /v1/alerts HTTP/1.1
Host: 127.0.0.1:47831
Content-Type: application/json

{
  "title": "Build finished",
  "body": "All 42 checks passed",
  "severity": "success",
  "source": "ci",
  "url": "https://ci.example.com/builds/42",
  "ttl_seconds": 20
}
```

Response: `201 Created`

```json
{
  "ok": true,
  "alert": {
    "id": "e9f8c7c9-1fbb-4e88-9a10-2f80b82f8d1f",
    "title": "Build finished",
    "body": "All 42 checks passed",
    "severity": "success",
    "source": "ci",
    "url": "https://ci.example.com/builds/42",
    "created_at_ms": 1796872632093,
    "expires_at_ms": 1796872652093,
    "dismissed_at_ms": null
  }
}
```

### Fields

| Field | Required | Notes |
| --- | --- | --- |
| `title` | no | Bold heading, max 80 characters. Falls back to the first line of `body`. |
| `body` | no | Detail text, max 1000 characters. `message` is an alias. |
| `severity` | no | `info`, `success`, `warning`, `error`. Aliases `notice`, `warn`, `err`, `critical` are accepted. |
| `source` | no | Short label shown in the bubble; defaults to `api`. |
| `url` | no | Absolute `http://` or `https://` link, max 2048 characters. Clicking the bubble opens it and dismisses the alert. |
| `ttl_seconds` | no | Display time, clamped to 1–86400; default 20. |

At least one of `title`/`body`/`message` must be non-empty. Control characters
are stripped; newlines and tabs are preserved. Long values are truncated with
an ellipsis. A `url` with another scheme (for example `file:` or `javascript:`)
is rejected with `422 Unprocessable Entity`.

A frontend with sound enabled also rings a severity-specific chime when the
alert is accepted. The chime repeats for up to 30 seconds and stops early when
the alert is dismissed. Sound is a local frontend setting (`PET_SOUND`,
`PET_SOUND_VOLUME`, or `--no-sound`) and does not change the HTTP response.

The desktop's **Disable alerts** menu item pauses display, expiry and chimes.
New alerts still return `201` and join the same 32-entry queue (oldest evicted
first). Pending alerts count toward `alert_count` and can be listed and
dismissed as usual.

**Enable alerts** resumes pending bubbles in queue order. Each pending timer
starts or continues when its bubble reaches the front. With sound enabled,
the desktop plays that alert's chime until the bubble leaves the front or
the 30-second limit is reached. While a bubble is waiting,
`expires_at_ms` is the deadline the alert would have if shown immediately.
`created_at_ms` always records receipt. Alerts sent while enabled retain
their usual deadlines measured from receipt.

### Other accepted bodies

Plain text (title becomes the first line):

```sh
curl -X POST http://127.0.0.1:47831/v1/alerts \
  -H 'Content-Type: text/plain' \
  --data 'Build finished'
```

A bare JSON string is also accepted:

```sh
curl -X POST http://127.0.0.1:47831/v1/alerts \
  -H 'Content-Type: application/json' \
  --data '"Build finished"'
```

HTML form / curl `-d` style:

```sh
curl -X POST http://127.0.0.1:47831/v1/alerts \
  -H 'Content-Type: application/x-www-form-urlencoded' \
  --data-urlencode 'title=Build finished' \
  --data-urlencode 'body=All checks passed' \
  --data-urlencode 'severity=success' \
  --data-urlencode 'url=https://ci.example.com/builds/42'
```

## Reading state

```http
GET /v1/state
```

```json
{
  "pet": {
    "name": "Mochi",
    "species": "cat",
    "level": 3,
    "xp": 127,
    "hunger": 22.0,
    "energy": 78.0,
    "happiness": 97.0,
    "cleanliness": 88.0,
    "asleep": false,
    "created_at_ms": 1796786232093,
    "last_tick_ms": 1796872632093
  },
  "mood": "excited",
  "alerts": [],
  "server": {
    "version": "0.1.0",
    "started_at_ms": 1796872631648,
    "uptime_ms": 444,
    "alert_count": 0
  }
}
```

`GET /v1/alerts` returns `{ "ok": true, "alerts": [...] }`.
`GET /v1/alerts/history` returns dismissed and expired alerts, newest last.

## Dismissing alerts

```http
DELETE /v1/alerts/{id}
POST   /v1/alerts/{id}/dismiss
POST   /v1/alerts/dismiss     # oldest active alert
DELETE /v1/alerts             # all alerts
```

A successful single dismissal returns `{ "ok": true, "dismissed": "<id>" }`.
Unknown, expired and previously dismissed IDs return `404`. Clearing counts
only active alerts. Expired alerts enter history with `dismissed_at_ms` set to
`null`, even if no client has read the queue since they expired.

## Interacting with the pet

```http
POST /v1/interact/feed
```

| Action | Effect |
| --- | --- |
| `feed` | reduces hunger, small happiness and XP gain |
| `play` | raises happiness, costs energy/hunger/cleanliness |
| `cuddle` (`pet`) | small happiness and XP gain |
| `sleep` (`nap`) | starts resting |
| `wake` | stops resting |
| `clean` (`bathe`) | restores cleanliness |
| `dance` | happiness burst, costs energy |

The response includes the updated pet:

```json
{
  "ok": true,
  "action": "feed",
  "mood": "happy",
  "pet": { "...": "..." }
}
```

## Status codes

| Code | Meaning |
| --- | --- |
| `200` | success |
| `201` | alert created |
| `204` | CORS preflight |
| `400` | malformed request, JSON, or unknown action |
| `401` | missing/invalid token |
| `404` | unknown route or alert id |
| `405` | method not allowed for a known path |
| `413`/`422` | body too large / alert has no content or an invalid URL |
| `500` | internal error |

All error responses are JSON:

```json
{ "ok": false, "error": "human-readable message" }
```

## CORS

Allowed methods: `GET, POST, DELETE, OPTIONS`.
Allowed headers: `Content-Type, Authorization, X-Pet-Token`.
A permissive `Access-Control-Allow-Origin: *` is sent unless disabled.
