// Shapes mirrored from the Rust side (src-tauri/src/{app,store,transfers}.rs).

export type Peer = {
    instanceId: string;
    name: string;
    os: string;
    host: string;
    port: number;
};

export type RecentPeer = {
    key: string;
    instanceId: string;
    name: string;
    os: string;
    host: string;
    port: number;
    lastConnected: string;
};

export type LogEntry = {
    time: string;
    level: string; // info | warn | error
    message: string;
};

export type Settings = {
    startOnBoot: boolean;
    /** The service for sign-in and, on Windows, the lock screen. Null where this install has none. */
    lockScreen: boolean | null;
    discoveryEnabled: boolean;
    trayEnabled: boolean;
    keepAwake: boolean;
    clipboardSync: boolean;
    autoAcceptFiles: boolean;
    checkUpdates: boolean;
    /** How this machine connects to others. It answers both. */
    transport: "websocket" | "quic";
    downloadDir: string;
    pinEnabled: boolean;
};

/** A transfer in flight. Mirrors Status in transfers.rs. */
export type TransferStatus = {
    direction: "send" | "receive";
    phase: "waiting" | "transferring" | "done" | "failed";
    name: string;
    peer: string;
    done: number;
    total: number; // -1 when the size isn't known
    index: number; // 1-based position within a batch
    count: number;
    message: string; // outcome text, set only on the terminal phases
};

/**
 * inFlight distinguishes a transfer that is still happening from one whose
 * card is only still on screen so its outcome can be read.
 */
export function inFlight(status?: TransferStatus): boolean {
    return !!status && (status.phase === "waiting" || status.phase === "transferring");
}

/** An incoming file waiting for this machine's user to accept or refuse. */
export type TransferOffer = {
    id: string;
    name: string;
    size: number; // -1 when the sender didn't declare one
    from: string;
    files: number | null; // how many files are in it, if it's a folder
};

/** Byte count for display. Mirrors size in words.rs. */
export function humanSize(n: number): string {
    if (n < 0) return "unknown size";
    if (n < 1024) return `${n} B`;
    const units = ["KB", "MB", "GB", "TB", "PB"];
    let size = n / 1024;
    let unit = 0;
    while (size >= 1024 && unit < units.length - 1) {
        size /= 1024;
        unit++;
    }
    return `${size.toFixed(1)} ${units[unit]}`;
}

/** Trailing path segment, for showing a picked file without its directory. */
export function baseName(path: string): string {
    const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
    return cut >= 0 ? path.slice(cut + 1) : path;
}

// Session states, mirroring State in core/src/session.rs.
export const STATE_IDLE = "idle";
export const STATE_CONTROLLING = "controlling";
export const STATE_BEING_CONTROLLED = "being_controlled";

export function osLabel(os: string): string {
    switch (os) {
        case "linux":
            return "Linux";
        case "windows":
            return "Windows";
        case "darwin":
            return "macOS";
        default:
            return os || "unknown";
    }
}
