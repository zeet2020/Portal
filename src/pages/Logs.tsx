import { useEffect, useRef, useState } from "react";
import {
    Box,
    Button,
    Chip,
    FormControlLabel,
    Paper,
    Stack,
    Switch,
    Typography,
} from "@mui/material";

import { Backend, Events } from "../lib/backend";
import type { LogEntry } from "../types";

type Props = {
    onToast: (msg: string) => void;
};

const LEVEL_COLOUR: Record<string, string> = {
    error: "#ff5d6c",
    warn: "#f4b942",
    info: "#93a0bd",
    debug: "#5f6b85",
};

/** Remembered per machine; a view preference, not a setting worth syncing. */
const DETAIL_KEY = "logs.detailed";

function loadDetailed(): boolean {
    try {
        return localStorage.getItem(DETAIL_KEY) === "1";
    } catch {
        return false;
    }
}

/** Renders the time part of an RFC3339 stamp, which is all that's useful here. */
function clock(iso: string): string {
    const t = Date.parse(iso);
    if (Number.isNaN(t)) return "";
    return new Date(t).toLocaleTimeString();
}

/**
 * Logs shows recent activity and errors.
 *
 * Toasts disappear, and the interesting failures happen while the window is
 * closed to the tray — a session dropping, a peer going away, a refused PIN.
 * This is where those go so they can be read afterwards.
 */
export function Logs({ onToast }: Props) {
    const [entries, setEntries] = useState<LogEntry[]>([]);
    // Debug lines (handshakes, round trips, connection attempts) are always
    // in the log file; here they'd drown out what most people come for.
    const [detailed, setDetailed] = useState(loadDetailed);
    const [logFile, setLogFile] = useState("");
    const shown = detailed ? entries : entries.filter((e) => e.level !== "debug");

    function toggleDetailed(on: boolean) {
        setDetailed(on);
        try {
            localStorage.setItem(DETAIL_KEY, on ? "1" : "0");
        } catch {
            // Private mode or blocked storage: the toggle still works this time.
        }
    }
    const bottom = useRef<HTMLDivElement | null>(null);

    useEffect(() => {
        (async () => {
            try {
                setEntries((await Backend.GetLogs()) ?? []);
                setLogFile(await Backend.LogFile());
            } catch (err) {
                onToast(`Could not load logs: ${err}`);
            }
        })();

        const off = Events.On("log:append", (e: any) => {
            setEntries((prev) => [...prev, e.data as LogEntry]);
        });
        return () => off?.();
    }, [onToast]);

    // Follow the tail, since new entries are the reason to be on this page.
    useEffect(() => {
        bottom.current?.scrollIntoView({ block: "end" });
    }, [shown.length]);

    async function clear() {
        try {
            await Backend.ClearLogs();
            setEntries([]);
        } catch (err) {
            onToast(`Could not clear logs: ${err}`);
        }
    }

    return (
        <Stack spacing={2.5}>
            <Paper sx={{ p: 2 }}>
                <Stack direction="row" spacing={1.5} sx={{ alignItems: "center", mb: 1 }}>
                    <Typography variant="overline" color="text.secondary">
                        Activity
                    </Typography>
                    <Chip size="small" label={shown.length} />
                    <Box sx={{ flexGrow: 1 }} />
                    <FormControlLabel
                        control={
                            <Switch
                                size="small"
                                checked={detailed}
                                onChange={(e) => toggleDetailed(e.target.checked)}
                            />
                        }
                        label={<Typography variant="body2">Show detailed logs</Typography>}
                    />
                    <Button size="small" variant="outlined" disabled={!entries.length} onClick={clear}>
                        Clear
                    </Button>
                </Stack>

                {shown.length === 0 ? (
                    <Typography variant="body2" color="text.secondary">
                        Nothing recorded yet. Connections, disconnections and errors appear here.
                    </Typography>
                ) : (
                    <Box
                        sx={{
                            maxHeight: 420,
                            overflowY: "auto",
                            fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
                            fontSize: 12.5,
                            lineHeight: 1.6,
                        }}
                    >
                        {shown.map((e, i) => (
                            <Box
                                key={i}
                                sx={{
                                    display: "flex",
                                    gap: 1.5,
                                    py: 0.35,
                                    borderBottom: i < shown.length - 1 ? "1px solid" : "none",
                                    borderColor: "divider",
                                }}
                            >
                                <Box component="span" sx={{ color: "text.secondary", flexShrink: 0 }}>
                                    {clock(e.time)}
                                </Box>
                                <Box
                                    component="span"
                                    sx={{
                                        color: LEVEL_COLOUR[e.level] ?? "text.secondary",
                                        flexShrink: 0,
                                        width: 44,
                                        textTransform: "uppercase",
                                        fontSize: 11,
                                    }}
                                >
                                    {e.level}
                                </Box>
                                {/* Messages can carry the raw error in brackets, so let
                                    them wrap rather than clipping the useful part. */}
                                <Box component="span" sx={{ minWidth: 0, wordBreak: "break-word" }}>
                                    {e.message}
                                </Box>
                            </Box>
                        ))}
                        <div ref={bottom} />
                    </Box>
                )}

                {/* Where to look after a restart, or to attach to a bug report. */}
                {logFile && (
                    <Typography variant="caption" color="text.secondary" sx={{ display: "block", mt: 1 }}>
                        Everything, detailed lines included, is also written to {logFile}
                    </Typography>
                )}
            </Paper>
        </Stack>
    );
}
