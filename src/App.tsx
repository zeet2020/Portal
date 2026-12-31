import { useCallback, useEffect, useMemo, useState } from "react";
import {
    Alert,
    Box,
    Button,
    Chip,
    Dialog,
    DialogActions,
    DialogContent,
    DialogContentText,
    DialogTitle,
    Snackbar,
    Stack,
    TextField,
    Tooltip,
    Typography,
} from "@mui/material";

import { Backend, Browser, Events } from "./lib/backend";

import { Sidebar } from "./components/Sidebar";
import { TransferCard } from "./components/TransferCard";
import { DEFAULT_NAV, type Nav } from "./lib/nav";
import { FileDrop } from "./pages/FileDrop";
import { Machines } from "./pages/Machines";
import { Manual } from "./pages/Manual";
import { Logs } from "./pages/Logs";
import { SettingsPage } from "./pages/SettingsPage";
import { About } from "./pages/About";
import {
    humanSize,
    inFlight,
    STATE_BEING_CONTROLLED,
    STATE_CONTROLLING,
    STATE_IDLE,
    type Peer,
    type RecentPeer,
    type Settings,
    type TransferOffer,
    type TransferStatus,
} from "./types";


/**
 * How long a finished transfer's card, or a connection problem, stays up
 * before retiring itself.
 */
const OUTCOME_LINGER_MS = 5000;

/** Heading for the current sidebar selection. */
function titleFor(nav: Nav): string {
    switch (nav.view) {
        case "manual":
            return nav.manual === "saved" ? "Saved connections" : "Connect by address";
        case "files":
            return "File drop";
        case "settings":
            switch (nav.settings) {
                case "transfers":
                    return "Transfers";
                case "security":
                    return "Security";
                case "logs":
                    return "Logs";
                default:
                    return "General";
            }
        default:
            return "Available machines";
    }
}

/** Banner copy for each session state, mirroring State in core/src/session.rs. */
function bannerFor(state: string, peerName: string) {
    const who = peerName || "remote machine";
    switch (state) {
        case STATE_CONTROLLING:
            return {
                severity: "success" as const,
                title: `Controlling ${who}`,
                sub: "Your keyboard and mouse are driving the remote machine. Double-tap Right Ctrl (or press Ctrl+Alt+Esc) to release instantly.",
            };
        case STATE_BEING_CONTROLLED:
            return {
                severity: "warning" as const,
                title: `Controlled by ${who}`,
                sub: "A remote machine is driving this computer.",
            };
        default:
            return {
                severity: "info" as const,
                title: "Idle",
                sub: "Pick a machine and jump to it.",
            };
    }
}

/** Distinguishes one problem from the next when the text is identical. */
let problemCounter = 0;
function nextProblemKey(): number {
    return ++problemCounter;
}

export function App() {
    const [nav, setNav] = useState<Nav>(DEFAULT_NAV);
    const [peers, setPeers] = useState<Map<string, Peer>>(new Map());
    const [recent, setRecent] = useState<RecentPeer[]>([]);
    const [state, setState] = useState<string>(STATE_IDLE);
    const [peerName, setPeerName] = useState("");
    const [self, setSelf] = useState<{ name: string; host: string; port: number } | null>(null);
    const [toast, setToast] = useState("");
    const [settingsError, setSettingsError] = useState("");
    const [staged, setStaged] = useState<string[]>([]);
    const [offer, setOffer] = useState<TransferOffer | null>(null);
    // Keyed by direction: this machine can be sending and receiving at once.
    const [transfers, setTransfers] = useState<Record<string, TransferStatus>>({});
    const [confirmExit, setConfirmExit] = useState(false);
    const [problem, setProblem] = useState<{ text: string; key: number } | null>(null);
    const [update, setUpdate] = useState<{ version: string; url: string } | null>(null);
    const [settings, setSettings] = useState<Settings>({
        startOnBoot: false,
        lockScreen: null,
        discoveryEnabled: true,
        trayEnabled: true,
        keepAwake: true,
        clipboardSync: true,
        autoAcceptFiles: false,
        checkUpdates: true,
        transport: "websocket",
        downloadDir: "",
        pinEnabled: false,
    });
    // A machine we tried to reach wants its PIN; the backend holds the attempt
    // and retries it with whatever is typed here.
    const [pinAsk, setPinAsk] = useState<{ name: string; wrong: boolean } | null>(null);
    const [pinTyped, setPinTyped] = useState("");

    const busy = state !== STATE_IDLE;
    // Either direction counts: a machine receiving shouldn't be staging a send
    // at the same time. A card only still up to show its outcome doesn't.
    const transferring = inFlight(transfers.send) || inFlight(transfers.receive);

    const upsertPeer = useCallback((peer: Peer) => {
        setPeers((prev) => new Map(prev).set(peer.instanceId, peer));
    }, []);

    const removePeer = useCallback((id: string) => {
        setPeers((prev) => {
            const next = new Map(prev);
            next.delete(id);
            return next;
        });
    }, []);

    const reloadRecent = useCallback(async () => {
        try {
            setRecent((await Backend.ListRecent()) ?? []);
        } catch (err) {
            console.error("ListRecent failed:", err);
        }
    }, []);

    // Backend events. Events.On returns an unsubscribe function, so
    // StrictMode's double-mount in dev doesn't leave duplicate listeners.
    useEffect(() => {
        const offAdd = Events.On("device:add", (e: any) => upsertPeer(e.data as Peer));
        const offRemove = Events.On("device:remove", (e: any) => removePeer(e.data as string));
        const offState = Events.On("state:change", (e: any) => {
            setState(e.data.state);
            setPeerName(e.data.peerName ?? "");
        });
        // Connection problems go to the card at the top, next to the state
        // they are about; the message arrives already written for a person and
        // the raw error is in the log. The counter makes an identical second
        // failure restart the timer instead of looking like nothing happened.
        const offError = Events.On("error", (e: any) =>
            setProblem({ text: String(e.data), key: nextProblemKey() }),
        );
        const offRecent = Events.On("recent:change", () => void reloadRecent());
        // A send retried through the PIN prompt went through: the staged
        // list is done with, as it would be after a send that never asked.
        const offSent = Events.On("files:sent", () => setStaged([]));
        const offPin = Events.On("pin:required", (e: any) => {
            setPinTyped("");
            setPinAsk(e.data as { name: string; wrong: boolean });
        });

        // Files dragged onto the drop zone arrive as native paths. Stage them
        // and show the page, so the next step (picking a target) is in view.
        const offDropped = Events.On("files:dropped", (e: any) => {
            const paths = (e.data as string[]) ?? [];
            if (paths.length === 0) return;
            setStaged((prev) => [...prev, ...paths.filter((p) => !prev.includes(p))]);
            setNav({ view: "files" });
        });
        const offOffer = Events.On("transfer:offer", (e: any) => setOffer(e.data as TransferOffer));
        // The sender gave up, so the prompt is stale — drop it rather than
        // letting someone answer a question nobody is listening to.
        const offWithdraw = Events.On("transfer:withdraw", (e: any) =>
            setOffer((prev) => (prev && prev.id === e.data ? null : prev)),
        );
        const offProgress = Events.On("transfer:progress", (e: any) => {
            const status = e.data as TransferStatus;
            setTransfers((prev) => ({ ...prev, [status.direction]: status }));
            // A finished transfer keeps its card briefly so the outcome is
            // read, then retires itself. Identity-checked on the way out, so a
            // transfer started meanwhile isn't cleared by the old one's timer.
            if (status.phase === "done" || status.phase === "failed") {
                setTimeout(() => {
                    setTransfers((prev) => {
                        if (prev[status.direction] !== status) return prev;
                        const next = { ...prev };
                        delete next[status.direction];
                        return next;
                    });
                }, OUTCOME_LINGER_MS);
            }
        });

        return () => {
            offAdd?.();
            offRemove?.();
            offState?.();
            offError?.();
            offRecent?.();
            offPin?.();
            offSent?.();
            offDropped?.();
            offOffer?.();
            offWithdraw?.();
            offProgress?.();
        };
    }, [upsertPeer, removePeer, reloadRecent]);

    // Ask once at start, then daily: Portal tends to run for weeks from the
    // tray. A failed check is silent — being offline is not news. The backend
    // returns nothing when checks are off or this is a dev build.
    useEffect(() => {
        if (!settings.checkUpdates) {
            setUpdate(null);
            return;
        }
        const check = () =>
            Backend.CheckUpdate()
                .then((u) => setUpdate(u.available ? { version: u.version, url: u.url } : null))
                .catch(() => {});
        check();
        const timer = setInterval(check, 24 * 60 * 60 * 1000);
        return () => clearInterval(timer);
    }, [settings.checkUpdates]);

    // Prime everything; events cover changes from here on.
    useEffect(() => {
        (async () => {
            // A session can be older than this window.
            try {
                const current = await Backend.SessionState();
                setState(current.state);
                setPeerName(current.peerName);
            } catch (err) {
                console.error("SessionState failed:", err);
            }
            try {
                setSelf(await Backend.Self());
            } catch (err) {
                console.error("Self failed:", err);
            }
            try {
                const devices = await Backend.ListDevices();
                for (const peer of devices ?? []) upsertPeer(peer as Peer);
            } catch (err) {
                console.error("ListDevices failed:", err);
            }
            await reloadRecent();
            try {
                setSettings((await Backend.GetSettings()) as Settings);
            } catch (err) {
                setSettingsError(String(err));
            }
        })();
    }, [upsertPeer, reloadRecent]);

    // Retires itself, like a finished transfer's card. Keyed on the object, so
    // a fresh problem restarts the clock rather than inheriting the old one's.
    useEffect(() => {
        if (!problem) return;
        const timer = setTimeout(() => {
            setProblem((current) => (current === problem ? null : current));
        }, OUTCOME_LINGER_MS);
        return () => clearTimeout(timer);
    }, [problem]);

    const sortedPeers = useMemo(
        () => [...peers.values()].sort((a, b) => a.name.localeCompare(b.name)),
        [peers],
    );
    const peerIds = useMemo(() => new Set(peers.keys()), [peers]);

    const patchSettings = useCallback(
        (patch: Partial<Settings>) => setSettings((prev) => ({ ...prev, ...patch })),
        [],
    );

    // Quitting mid-transfer throws away whatever has moved so far, and
    // mid-session it drops the other machine's keyboard — worth one question.
    // Nothing in flight, nothing to ask about.
    function requestExit() {
        if (busy || transferring) setConfirmExit(true);
        else void Backend.Quit();
    }

    function respondOffer(accept: boolean) {
        const pending = offer;
        setOffer(null);
        if (!pending) return;
        // Fire and forget: the answer either reaches the waiting handler or
        // the offer already timed out, and neither needs anything back here.
        Backend.RespondTransfer(pending.id, accept).catch((err) =>
            setToast(`Could not answer the transfer: ${err}`),
        );
    }

    // Fire and forget: a failed retry reports itself through the error event,
    // or asks again with "wrong" set. Empty cancels the held attempt.
    function answerPin(pin: string) {
        setPinAsk(null);
        setPinTyped("");
        Backend.SubmitPIN(pin).catch(() => {});
    }

    async function disconnect() {
        try {
            await Backend.Disconnect();
        } catch (err) {
            setToast(`Could not exit: ${err}`);
        }
    }

    const banner = bannerFor(state, peerName);

    return (
        <Box sx={{ display: "flex", minHeight: "100vh" }}>
            <Sidebar
                nav={nav}
                setNav={setNav}
                savedCount={recent.length}
                onExit={requestExit}
            />

            <Box component="main" sx={{ flexGrow: 1, p: 3, minWidth: 0 }}>
                {/* Header: page title, plus this machine's own address so it
                    can be read off here and typed into another machine. */}
                <Stack
                    direction="row"
                    spacing={1.5}
                    sx={{ alignItems: "center", mb: 2 }}
                >
                    <Typography variant="h6" sx={{ fontWeight: 700, flexGrow: 1 }}>
                        {titleFor(nav)}
                    </Typography>
                    {update && (
                        <Tooltip title="Open the release page to download it">
                            <Chip
                                size="small"
                                color="primary"
                                label={`Update available: ${update.version}`}
                                onClick={() => Browser.OpenURL(update.url)}
                            />
                        </Tooltip>
                    )}
                    {self && (
                        <Tooltip title={`${self.name} — give this address to another machine`}>
                            <Chip
                                size="small"
                                variant="outlined"
                                sx={{ fontVariantNumeric: "tabular-nums" }}
                                label={self.host ? `${self.host}:${self.port}` : self.name}
                            />
                        </Tooltip>
                    )}
                </Stack>

                {/* Its own card rather than a rewrite of the session banner
                    below: what this machine is doing is still worth reading
                    while a problem is on screen. Clears itself either way. */}
                {problem && (
                    <Alert
                        severity="error"
                        variant="outlined"
                        sx={{ mb: 2.5 }}
                        onClose={() => setProblem(null)}
                    >
                        <Typography variant="body2">{problem.text}</Typography>
                    </Alert>
                )}

                {/* Above the session banner: a transfer is the thing actually
                    happening right now, and it is unrelated to whether a
                    control session is up. */}
                {transfers.send && <TransferCard status={transfers.send} />}
                {transfers.receive && <TransferCard status={transfers.receive} />}

                <Alert
                    severity={banner.severity}
                    variant="outlined"
                    sx={{ mb: 2.5 }}
                    action={
                        busy ? (
                            <Button color="error" size="small" onClick={disconnect}>
                                Exit
                            </Button>
                        ) : undefined
                    }
                >
                    <Typography sx={{ fontWeight: 600 }}>{banner.title}</Typography>
                    <Typography variant="body2" color="text.secondary">
                        {banner.sub}
                    </Typography>
                </Alert>

                {nav.view === "machines" && (
                    <Machines
                        peers={sortedPeers}
                        busy={busy}
                        discoveryEnabled={settings.discoveryEnabled}
                    />
                )}
                {nav.view === "manual" && (
                    <Manual
                        section={nav.manual ?? "connect"}
                        recent={recent}
                        peerIds={peerIds}
                        busy={busy}
                        onToast={setToast}
                        onRecentChanged={reloadRecent}
                    />
                )}
                {nav.view === "files" && (
                    <FileDrop
                        staged={staged}
                        setStaged={setStaged}
                        peers={sortedPeers}
                        recent={recent}
                        busy={transferring}
                        onToast={setToast}
                    />
                )}
                {nav.view === "settings" && nav.settings === "logs" && (
                    <Logs onToast={setToast} />
                )}
                {nav.view === "settings" && nav.settings === "about" && <About />}
                {nav.view === "settings" && nav.settings !== "logs" && nav.settings !== "about" && (
                    <SettingsPage
                        section={nav.settings ?? "general"}
                        settings={settings}
                        settingsError={settingsError}
                        onChange={patchSettings}
                        onToast={setToast}
                    />
                )}
            </Box>

            {/* The sender is holding the connection open waiting on this, and
                gives up after a minute — so it's a modal, not a notification. */}
            <Dialog open={!!offer} onClose={() => respondOffer(false)}>
                <DialogTitle>Incoming {offer?.files != null ? "folder" : "file"}</DialogTitle>
                <DialogContent>
                    <DialogContentText component="div">
                        <Typography variant="body2">
                            <strong>{offer?.from}</strong> wants to send you:
                        </Typography>
                        <Typography variant="body2" sx={{ mt: 1, fontWeight: 600 }}>
                            {offer?.name}
                        </Typography>
                        <Typography variant="caption" color="text.secondary">
                            {offer?.files != null &&
                                `Folder with ${offer.files} ${offer.files === 1 ? "file" : "files"} · `}
                            {humanSize(offer?.size ?? -1)} · saved to {settings.downloadDir}
                        </Typography>
                    </DialogContentText>
                </DialogContent>
                <DialogActions>
                    <Button color="inherit" onClick={() => respondOffer(false)}>
                        Refuse
                    </Button>
                    <Button variant="contained" onClick={() => respondOffer(true)}>
                        Accept
                    </Button>
                </DialogActions>
            </Dialog>

            <Dialog open={!!pinAsk} onClose={() => answerPin("")}>
                <DialogTitle>{pinAsk?.name} needs its PIN</DialogTitle>
                <DialogContent>
                    <DialogContentText variant="body2" sx={{ mb: 1.5 }}>
                        {pinAsk?.wrong
                            ? "Wrong PIN, try again."
                            : "Enter the PIN set on that machine under Settings → Security."}
                    </DialogContentText>
                    <TextField
                        autoFocus
                        fullWidth
                        size="small"
                        type="password"
                        label="PIN"
                        error={!!pinAsk?.wrong}
                        value={pinTyped}
                        onChange={(e) => setPinTyped(e.target.value)}
                        onKeyDown={(e) => {
                            if (e.key === "Enter" && pinTyped) answerPin(pinTyped);
                        }}
                        slotProps={{ htmlInput: { autoComplete: "off" } }}
                    />
                </DialogContent>
                <DialogActions>
                    <Button color="inherit" onClick={() => answerPin("")}>
                        Cancel
                    </Button>
                    <Button variant="contained" disabled={!pinTyped} onClick={() => answerPin(pinTyped)}>
                        Connect
                    </Button>
                </DialogActions>
            </Dialog>

            <Dialog open={confirmExit} onClose={() => setConfirmExit(false)}>
                <DialogTitle>Exit Portal?</DialogTitle>
                <DialogContent>
                    <DialogContentText component="div">
                        <Typography variant="body2">
                            {transferring
                                ? "A file transfer is still running and will be lost."
                                : "A session is active — the other machine loses this keyboard and mouse."}
                        </Typography>
                    </DialogContentText>
                </DialogContent>
                <DialogActions>
                    <Button color="inherit" onClick={() => setConfirmExit(false)}>
                        Stay
                    </Button>
                    <Button color="error" variant="contained" onClick={() => void Backend.Quit()}>
                        Exit
                    </Button>
                </DialogActions>
            </Dialog>

            <Snackbar
                open={!!toast}
                autoHideDuration={5000}
                onClose={() => setToast("")}
                anchorOrigin={{ vertical: "bottom", horizontal: "center" }}
            >
                <Alert severity="error" variant="filled" onClose={() => setToast("")}>
                    {toast}
                </Alert>
            </Snackbar>
        </Box>
    );
}
