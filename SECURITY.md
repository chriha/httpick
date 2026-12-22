# Security

Please report a vulnerability privately through **Security → Report a vulnerability** on GitHub, not in a public
issue. Leave real tokens and hostnames out of the report.

Only the latest version gets fixes.

## How httpick treats your secrets

- Values live in `httpick.env.yaml`, which `httpick init` has Git ignore. httpick warns while Git would pick it up.
- Values you change in the app are stored outside of the project, in `~/.local/state/httpick`, readable only by you.
  They are not encrypted.
- Requests go through `curl`, which gets them on standard input, so tokens do not show in the process list.
- Tokens do show on screen, and "Copy as cURL" copies them.
- httpick sends nothing anywhere except the requests you send.
