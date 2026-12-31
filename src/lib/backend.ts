// The one place that knows this window is hosted by Tauri. Everything the UI
// asks of the Rust side (src-tauri/src/app.rs) goes through here.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type { LogEntry, Peer, RecentPeer, Settings } from "../types";

export type AboutInfo = { version: string; protocol: number; fingerprint: string };
type SelfInfo = { name: string; host: string; port: number };
type SessionState = { state: string; peerName: string };
type UpdateInfo = { available: boolean; version: string; url: string };

const setSwitch = (name: string) => (on: boolean) => invoke<void>("set_switch", { switch: name, on });

export const Backend = {
    About: () => invoke<AboutInfo>("about"),
    CheckUpdate: () => invoke<UpdateInfo>("check_update"),
    ChooseDownloadDir: () => invoke<string>("choose_download_dir"),
    ClearLogs: () => invoke<void>("clear_logs"),
    Connect: (key: string) => invoke<void>("connect", { key }),
    ConnectManual: (host: string, port: number) => invoke<void>("connect_manual", { host, port }),
    ConnectRecent: (key: string) => invoke<void>("connect", { key }),
    Disconnect: () => invoke<void>("disconnect"),
    ForgetRecent: (key: string) => invoke<void>("forget_recent", { key }),
    GetLogs: () => invoke<LogEntry[]>("get_logs"),
    GetSettings: () => invoke<Settings>("get_settings"),
    ListDevices: () => invoke<Peer[]>("list_devices"),
    ListRecent: () => invoke<RecentPeer[]>("list_recent"),
    LogFile: () => invoke<string>("log_file"),
    Quit: () => invoke<void>("quit"),
    RefreshDevices: () => invoke<void>("refresh_devices"),
    RespondTransfer: (id: string, accept: boolean) => invoke<void>("respond_transfer", { id, accept }),
    SelectFiles: () => invoke<string[]>("select_files", { folders: false }),
    SelectFolders: () => invoke<string[]>("select_files", { folders: true }),
    Self: () => invoke<SelfInfo>("self_info"),
    SendFiles: (target: string, paths: string[]) => invoke<void>("send_files", { target, paths }),
    SessionState: () => invoke<SessionState>("session_state"),
    SetAutoAcceptFiles: setSwitch("autoAcceptFiles"),
    SetCheckUpdates: setSwitch("checkUpdates"),
    SetClipboardSync: setSwitch("clipboardSync"),
    SetDiscoveryEnabled: setSwitch("discoveryEnabled"),
    SetKeepAwake: setSwitch("keepAwake"),
    SetLockScreen: setSwitch("lockScreen"),
    SetPIN: (pin: string) => invoke<void>("set_pin", { pin }),
    SetPINEnabled: setSwitch("pinEnabled"),
    SetStartOnBoot: setSwitch("startOnBoot"),
    SetTransport: (transport: Settings["transport"]) => invoke<void>("set_transport", { transport }),
    SetTrayEnabled: setSwitch("trayEnabled"),
    SubmitPIN: (pin: string) => invoke<void>("submit_pin", { pin }),
};

export const Browser = {
    OpenURL: (url: string) => invoke<void>("open_url", { url }),
};

/** Tauri unsubscribes asynchronously; React effects want it done at once. */
function on<T>(name: string, handler: (data: T) => void): () => void {
    let live = true;
    const unlisten: Promise<UnlistenFn> = listen<T>(name, (e) => {
        if (live) handler(e.payload);
    });
    return () => {
        live = false;
        void unlisten.then((stop) => stop());
    };
}

/**
 * Drops arrive for the window, not for an element. The target is whatever
 * carries data-file-drop-target, as long as it's on screen and usable.
 *
 * Where in the window the drop landed is ignored: the position Tauri reports
 * is off by the display's scale factor on Linux.
 */
function onFilesDropped(handler: (paths: string[]) => void): () => void {
    const target = () => {
        const el = document.querySelector("[data-file-drop-target]");
        return el && !el.closest("[inert]") ? el : null;
    };
    const highlight = (over: boolean) => target()?.classList.toggle("file-drop-target-active", over);
    const offs = [
        on("tauri://drag-enter", () => highlight(true)),
        on("tauri://drag-leave", () => highlight(false)),
        on<{ paths: string[] }>("tauri://drag-drop", ({ paths }) => {
            highlight(false);
            if (target() && paths.length > 0) handler(paths);
        }),
    ];
    return () => offs.forEach((off) => off());
}

export const Events = {
    On(name: string, handler: (e: { data: any }) => void): () => void {
        const wrapped = (data: unknown) => handler({ data });
        return name === "files:dropped" ? onFilesDropped(wrapped) : on(name, wrapped);
    },
};
