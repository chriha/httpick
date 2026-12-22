# Security

Please report a vulnerability privately through **Security → Report a vulnerability** on GitHub, not in a public
issue. Leave real tokens and hostnames out of the report.

Only the latest version gets fixes.

## How httpick treats your secrets

- Values live in `httpick.env.yaml`, which `httpick init` has Git ignore. httpick warns while Git would pick it up.
- Values you change in the app are stored outside of the project, in `~/.local/state/httpick`, readable only by you.
  They are not encrypted.
- Requests go through `curl`, which gets them on standard input, so tokens do not show in the process list.
- Responses and cookies stay in memory. While curl runs, and while a response is compared or open in your editor, they
  are in a temporary folder that only you can open.
- Placeholders inside of a response are never filled in, so a server cannot ask for your variables.
- Tokens do show on screen, and "Copy as cURL" copies them.
- The command you give to `|` runs in your shell. Nothing in an `.http` file can start one.
- httpick sends nothing anywhere except the requests you send.
