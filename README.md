# Portal

Share one keyboard and mouse between computers on your network. Pick a machine
and **Jump to** it. The clipboard is shared while connected, and files and
folders can be sent at any time. For Linux and Windows.

**Double-tap Right Ctrl** to come back.

## Install

Download from [Releases](https://github.com/zeet2020/Portal/releases) and
install on every machine. On Linux, log out and back in once so Portal can use
the keyboard and mouse.

Windows support is new and little tested.

## Security

Connections are encrypted and accepted only from the local network. **Set a PIN
in Settings → Security: without one, anything on your network can control the
machine.**

## Build

Needs Rust and Node 22. On Linux, also `libwebkit2gtk-4.1-dev` and
`libgtk-3-dev`.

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
