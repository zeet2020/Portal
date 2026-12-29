# Portal

Share one keyboard and mouse between computers on your local network. No
account, no server. Pick a machine and **Jump to** it. The clipboard is shared
while connected: text, and files and folders, which are fetched when you paste
them. They can also be sent at any time. For Linux and Windows.

**Double-tap Right Ctrl** to come back.

![Portal listing the machines it found](docs/screenshot.png)

## Install

Download from [Releases](https://github.com/zeet2020/Portal/releases) and
install on every machine. On Linux, log out and back in once so Portal can use
the keyboard and mouse.

Windows support is new and little tested.

## Security

Portal connects only within the local network, and everything is encrypted. **Set
a PIN in Settings → Security: without one, anything on your network can control
the machine.**

Only the daily check for a new version goes online, to GitHub. Settings →
General turns it off.

## Build

Needs Rust and Node 22. On Linux, also `libwebkit2gtk-4.1-dev`,
`libgtk-3-dev` and `libayatana-appindicator3-dev`.

```sh
npm install
npx tauri dev           # run
npx tauri build         # make installers
cargo test --workspace
```

`core/` holds the networking and input code, `src-tauri/` the app, and `src/`
the interface.

## License

[MIT](LICENSE)
