# httpick

A terminal interface for the `.http` files in your repository. It lists every request it finds, sends them, shows
everything about the response, and reloads when a file changes.

![httpick with a list of requests on the left and a JSON response on the right](docs/screenshot.png)

## Install

With [Homebrew](https://brew.sh), on macOS or Linux:

```sh
brew install chriha/httpick/httpick
```

`brew upgrade httpick` updates it.

### From source

You need Rust 1.90 or newer, `make`, `curl`, and `unzip`, on macOS or Linux.

```sh
git clone https://github.com/chriha/httpick
cd httpick
make install
```

This puts `httpick` in `~/.local/bin`, which must be on your `PATH`. For another place, use
`make install PREFIX=/usr/local`. `make uninstall` removes it.

The first run downloads the native part of [OpenTUI](https://github.com/anomalyco/opentui), which draws the interface.

## Use

```sh
httpick              # the folder you are in
httpick path/to/api  # only this folder
httpick init         # set up an environment file
httpick run api/users.http --name login --env stage   # send one request and print the response
```

Folders that start with a dot are skipped, unless you open one directly: `httpick .requests`.

Press `?` for all keys. The important ones:

| Key | |
| --- | --- |
| `enter` | Send the request |
| `s` | Set the variables of this request |
| `E` | Switch environment |
| `C` | Forget the cookies of this environment |
| `i` | Edit the request in `$VISUAL` or `$EDITOR`, or else Vim, at the cursor |
| `tab`, `1` to `4` | Body, Headers, Request, Timing |
| `a` | Send the request again whenever it changes in its file |
| `<`, `>` | Go through the last 10 responses of the request |
| `d` | Show what changed since the response before |
| `\|` | Run the response through a command, such as `jq .items` |
| `o`, `S` | Open the response in the editor, or save it to a file |
| `c` | Copy as cURL |
| `*` | Show or hide secrets |
| `/` | Filter the list, or search the text |
| `esc` | Cancel, clear, or go back to the list |

The response and the request have a cursor that moves as in Vim: `h j k l w b e 0 $ g G`. Select with `v` or `V` and
copy with `y`. `Y` copies everything.

To add a request, paste a `curl` command, such as "Copy as cURL" in the browser's developer tools. httpick asks, then
appends it to the file of the selected request.

Secrets show as `••••••••` until you press `*`, so that you can share your screen. These are the values of the headers
`Authorization`, `Proxy-Authorization`, `Cookie`, and `Set-Cookie`, and of all headers and variables with `token`,
`secret`, `password`, `api-key`, or `api_key` in their name. They are sent and copied as they are. Response bodies are
not masked; [SECURITY.md](SECURITY.md) lists what else is not.

With `a`, httpick sends the request again as soon as you save a change to it or to its variables. It does not where a
value is missing or the environment wants a confirmation, and it stops if the method or the environment changes.

Cookies go along with later requests, separately for each environment. Not with a request that has a `Cookie` header or
a `# @no-cookie-jar` comment, and not with "Copy as cURL".

Responses and cookies are only kept in memory, and gone when you quit. Quitting also ends a command that is
still running on a response.

## Variables

A request can hold placeholders such as `{{horse_id}}`. Their values come from, in this order:

1. What you set with `s`. This is kept for each project and environment, **outside of your repository**, in
   `~/.local/state/httpick` (or `$XDG_STATE_HOME/httpick`).
2. `@horse_id = 7` lines in the `.http` file.
3. `httpick.env.yaml`.

If a value is missing, httpick asks for it before it sends the request.

`{{$uuid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`, and `{{$env.NAME}}` always work.

### Values from other responses

Name a request with `### login` or `# @name login`, and others can use its response:

```http
### login
POST {{domain}}/login

### Show me
GET {{domain}}/me
Authorization: Bearer {{login.response.body.$.token}}
```

`body.$.items[0].id` picks a value from JSON, `body` is all of it, and `headers.Location` is a header. The name means a
request in the same file, or else the only one with that name in the project. If `login` has not been sent yet in this
environment, httpick asks before it sends it.

### httpick.env.yaml

One file in the folder where you start httpick holds all environments. httpick never looks in the folders above it:

```yaml
shared:                # for every environment
  horse_id: 7

local:
  domain: http://localhost:8000
  token: secret
  providers/acme:      # only for requests in this folder
    token: other-secret

production:
  confirm: true        # ask before sending anything but GET, HEAD, and OPTIONS
  domain: https://example.com
```

An environment with `confirm: true` shows in red. While the file cannot be read, the last values that could be read
stay in use. If there are none, because it was broken when httpick started, the environment shows in red and anything
but GET, HEAD, and OPTIONS is confirmed first, as the file may hold a `confirm: true`.

`httpick init` creates it, has Git ignore it, and writes an `httpick.env.yaml.example` with the names but no values.
Commit the example. If the project has `http-client.env.json` files, as JetBrains IDEs use, their values are taken over.

## In scripts

`httpick run` prints the body of the response to standard output and everything else to standard error. It fails if the
status is 400 or higher.

```sh
httpick run api/users.http --name "Show me" | jq .email
httpick run api/users.http --name "Show me" --var domain=https://example.com
```

It uses the same values and the same environment as the interface. `--env` picks another one, and `--var` sets single
values. Where there is no `httpick.env.yaml`, such as in CI, take secrets from the environment with `{{$env.TOKEN}}`:
`--var` would show them in the process list.

Nobody is there to ask, so requests whose responses are needed are sent first. In an environment with `confirm: true`,
anything but GET, HEAD, and OPTIONS needs `--yes`.

## What works in .http files

Requests separated by `###`, names, headers, bodies, bodies from a file (`< ./body.json`), URLs over several lines,
`@name = value`, and the comments `# @name`, `# @no-redirect`, `# @insecure`,
`# @no-cookie-jar`, and `# @timeout`.

`# @timeout` takes seconds (`10` or `10 s`), milliseconds (`500 ms`), or minutes (`2 m`), in whole numbers, with or
without the space. With any other value the request has no time limit, and httpick says so: in the status line, and
with `httpick run` on standard error.

Not yet: scripts (`< {% %}` and `> {% %}` are skipped, and httpick says so), WebSocket, gRPC, and
GraphQL requests.

## License

[MIT](LICENSE). A built `httpick` also contains OpenTUI and the libraries in it, among them FFmpeg under the LGPL 2.1.
Their licenses are in the `licenses` folder of each [release](https://github.com/chriha/httpick/releases), and in
`vendor/opentui-native` after you run `make install`. Include them if you pass on a build.
