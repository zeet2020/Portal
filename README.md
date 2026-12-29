# Portal

Share one keyboard and mouse across several computers on a LAN: a software KVM,
like Barrier, Input Leap or Synergy. Pick a machine and **Jump to** it; there is
no screen-edge warping. Every install can drive another or be driven.

Rust + Tauri 2, for Linux and Windows. A port of the Go version, and compatible
with it: the two find, control and send files to each other, and this one takes
over an existing install's settings, identity and pairings. Folders and QUIC
need this version on both machines.

## Use

- **Double-tap Right Ctrl** lets go of the other machine at once.
  **Ctrl+Alt+Esc** does too. Held keys are released however a session ends.
- **Clipboard** is shared both ways while a session lasts.
- **File drop** sends files and whole folders, outside a session. Someone has to
  accept them on the other machine, unless it is set to accept automatically. A
  folder arrives complete or not at all. Links and file permissions are not
  carried over.
- **Connection protocol** (Settings → General) is how this machine connects to
  others. Every machine answers both.
  - *WebSocket* (TCP) is the default and works with every version.
  - *QUIC* (UDP) copes better with packet loss, such as on weak Wi-Fi.

## Security

- **LAN only.** Connections from anywhere else are dropped before anything is
  read from them.
- **Encrypted.** TLS 1.3 always, on either protocol.
- **Remembered keys.** A machine's key is pinned on first contact, and a changed
  one is refused, like SSH. A typed address has no known key; use a PIN.
- **PIN.** Settings → Security. Machines connecting here must prove they know
  it, and this one proves it back before they send a keystroke or a file. It
  never crosses the network, and wrong guesses are limited to one a second.

**Without a PIN, anything on your network can control the machine.**

## Coming from the Go version

- **Linux:** install the `.deb` or `.rpm`; it replaces the old package.
- **Windows:** uninstall the old one *first*. Its uninstaller removes the
  firewall rule both use. Then switch *Start Portal on login* off and on again.

Settings and pairings are kept.

## Linux permissions

The `.deb` and `.rpm` set this up; log out and back in after installing. For an
AppImage or a build of your own:

```sh
sudo cp src-tauri/linux/99-portal.rules /etc/udev/rules.d/
sudo cp src-tauri/linux/modules-load.conf /etc/modules-load.d/portal.conf
sudo modprobe uinput
sudo udevadm control --reload-rules && sudo udevadm trigger
sudo usermod -aG input "$USER"   # then log out and back in
```

This lets programs you run read the keyboard, whichever window has focus.

## Known limits

- Windows draws no cursor when no mouse is attached, though movement and clicks
  work. Attach any mouse.
- On Windows, UAC prompts and programs running as administrator are out of
  reach unless Portal is elevated too.

## Develop

Needs Rust, Node 22, and on Linux `libwebkit2gtk-4.1-dev` and `libgtk-3-dev`.

```sh
npm install
npx tauri dev              # run it
npx tauri build            # installers, in target/release/bundle
cargo test --workspace     # uses virtual input devices only
```

- `core/` is everything that isn't user interface: protocol, encryption,
  transports, discovery, capture, injection, sessions.
- `src-tauri/` is the application around it. `src/` is the React interface.

Two machines connect only if `PROTOCOL_VERSION` in `core/src/protocol.rs`
matches. Bump it when the handshake or input frames change.

To release: `git tag v0.2.0 && git push origin v0.2.0`.
