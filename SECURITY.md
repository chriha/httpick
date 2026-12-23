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
- Secrets are masked on screen, as `••••••••`, until you press `*`: in the URL line, the Request, Headers, and Timing
  tabs, and the variables dialog, except for the field you are in. httpick knows them by name: the headers
  `Authorization` (its scheme shows), `Proxy-Authorization`, `Cookie`, and `Set-Cookie`, and headers and variables with
  `token`, `secret`, `password`, `api-key`, or `api_key` in their name.
- Not masked: response bodies, also when compared or run through a command, what is written out in a URL, a request
  body, or a script, secrets with other names, the URL in the question before sending, and, in the Timing tab, a secret
  that a redirect puts into the URL encoded in another way than it was sent.
  Nor is anything in your editor or in the output of `httpick run`.
- Copying always copies the real values, from masked text and as cURL. httpick says so when a copy holds credentials it
  knows by name.
- The command you give to `|` runs in your shell. Nothing in an `.http` file can start one.
- httpick sends nothing anywhere except the requests you send.
