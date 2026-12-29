# Examples

## Scan to webhook

Example idea by Michael Benjamin (Nyria).

`scan_to_webhook.rs` uses the library's `webhook` module to run a single crypto scan for several
pairs on one exchange: `exchange` equals `EXCHANGE`, `name` is in the `SYMBOLS` list, and
`change` is greater than `MIN_CHANGE`. It then previews or sends one JSON message per matching pair.

Configure the scanner and webhook in `.env` (see [`.env.example`](../.env.example) and the
[main README](../docs/README.md#configuring-an-http-endpoint-locally)), then run from the
repository root. There is no default webhook URL.

```bash
# Dry run (default)
cargo run --features webhook --example scan_to_webhook

# Try a dry run that matches more pairs
MIN_CHANGE=-100 cargo run --features webhook --example scan_to_webhook

# Actually send
cargo run --features webhook --example scan_to_webhook -- --send

# Or use the CLI directly
ot-screener scan crypto --preset crypto_price \
  --filter 'exchange:equal:BINANCE' \
  --filter 'name:in_range:["BTCUSDT","ETHUSDT","SOLUSDT"]' \
  --filter 'change:greater:3' \
  --webhook
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `SYMBOLS` | `BTCUSDT,ETHUSDT,SOLUSDT` | Comma-separated pairs |
| `EXCHANGE` | `BINANCE` | Exchange to scan |
| `MIN_CHANGE` | `3.0` | Match when the percentage change is strictly greater |
| `SEND` | unset | Set to `1` to send, as an alternative to `--send` |
| `OT_SCREENER_WEBHOOK_URL` | unset, required | HTTPS endpoint receiving the POST (HTTP only for local testing) |
| `OT_SCREENER_WEBHOOK_TOKEN` | unset | Optional bearer token |
| `OT_SCREENER_WEBHOOK_SECRET` | unset | Optional HMAC-SHA256 signing secret |
| `OT_SCREENER_WEBHOOK_SUCCESS_FIELD` | unset | Top-level JSON response field to check |
| `OT_SCREENER_WEBHOOK_SUCCESS_VALUES` | unset | Comma-separated values that count as delivered |
| `OT_SCREENER_WEBHOOK_MESSAGE` | `Alert: {ticker}` | Message template |
| `OT_SCREENER_WEBHOOK_STATE_FILE` | `./ot-screener-webhook-state.json` | Dedupe state |
| `OT_SCREENER_WEBHOOK_TIMEOUT` | `15` | Request timeout in seconds |

### Nyria

1. Create a strategy in Nyria and add the pairs you want to scan.
2. Add a paper bot to the strategy, so the first messages create simulated trades only.
3. Copy the strategy token from the strategy's Integration tab. See the
   [Nyria REST API documentation](https://docs.nyria.io/rest-api).

Add these lines to `.env`:

```dotenv
OT_SCREENER_WEBHOOK_URL=https://api.nyria.io/v1/alerts
OT_SCREENER_WEBHOOK_TOKEN=your-strategy-token
OT_SCREENER_WEBHOOK_MESSAGE='BUY {symbol}'
```

Run the dry run first, then add `--send`. Nyria's response includes the order id.
The same feature works with any webhook that accepts `{"message": ...}`.
Nyria accepts up to 6 alerts per minute per strategy, so space out scans with many matches.

### Duplicates

Each instrument is sent at most once per UTC day (reset at 00:00 UTC). Only successful (2xx)
sends that pass the optional success check are recorded. Dry runs do not modify the state file. A refused or failed alert (for example, a 409 for a duplicate, or a network error) no longer
stops the run: it is reported and not recorded, and the remaining alerts are still sent.
The command exits with an error at the end if any delivery failed. Failed sends are not retried
automatically; after a timeout, check the receiver before running again. Use an absolute
`OT_SCREENER_WEBHOOK_STATE_FILE` path in cron and a separate file for each destination.

### Success check

By default, any 2xx response counts as delivered. To also check the response body, set both
`OT_SCREENER_WEBHOOK_SUCCESS_FIELD` and `OT_SCREENER_WEBHOOK_SUCCESS_VALUES` to the field and
values your receiver returns on success. Nyria returns `"status": "processed"` when the alert
reached the strategy, and `"status": "rejected"` when it refused the alert:

```dotenv
OT_SCREENER_WEBHOOK_SUCCESS_FIELD=status
OT_SCREENER_WEBHOOK_SUCCESS_VALUES=processed
```

A rejected alert is reported with the response body and is not recorded; the scan continues
with the remaining alerts. Nyria also returns `"duplicate"` when it already had the alert;
add it to the list if you want those recorded too.

### Security

Webhook URLs must use HTTPS. Plain HTTP is allowed only for `localhost`, `127.0.0.1` and
`[::1]`, for local testing. Redirects are never followed: a 3xx response is a failed delivery
and is not recorded.

If `OT_SCREENER_WEBHOOK_SECRET` is set, each request carries `X-OT-Timestamp` (Unix seconds)
and `X-OT-Signature: sha256=<HMAC-SHA256 of "<timestamp>.<raw body>">`. Verify the raw body
before parsing it, for example in Python:

```python
import hashlib, hmac, time

def verify(secret, headers, body):
    ts = headers["X-OT-Timestamp"]
    expected = "sha256=" + hmac.new(secret.encode(), ts.encode() + b"." + body, hashlib.sha256).hexdigest()
    fresh = abs(time.time() - int(ts)) <= 300
    return fresh and hmac.compare_digest(expected, headers["X-OT-Signature"])
```

Treat missing or malformed headers as failed verification.
