import { useState } from "react";
import { Button, Paper, Stack, TextField, Typography } from "@mui/material";

import { Backend } from "../lib/backend";
import type { ManualSection } from "../lib/nav";
import type { RecentPeer } from "../types";
import { SavedSection } from "./Saved";

type Props = {
    section: ManualSection;
    recent: RecentPeer[];
    peerIds: Set<string>;
    busy: boolean;
    onToast: (msg: string) => void;
    onRecentChanged: () => void;
};

/**
 * Manual is the fallback path when discovery can't see a peer — multicast
 * filtered, different subnet, or a machine that has deliberately turned
 * discovery off.
 */
export function Manual({
    section,
    recent,
    peerIds,
    busy,
    onToast,
    onRecentChanged,
}: Props) {
    const [host, setHost] = useState("");
    const [port, setPort] = useState("");
    const [connecting, setConnecting] = useState(false);

    async function connect() {
        const h = host.trim();
        const p = parseInt(port.trim(), 10);
        if (!h) {
            onToast("Enter the other machine's IP address.");
            return;
        }
        if (!Number.isInteger(p) || p <= 0 || p > 65535) {
            onToast("Enter a valid port (see the other machine's address in its sidebar).");
            return;
        }
        setConnecting(true);
        try {
            await Backend.ConnectManual(h, p);
            setHost("");
            setPort("");
        } catch {
            // Shown at the top of the page by the backend's error event; the
            // typed address is left in place so it can be corrected and
            // retried rather than entered again.
        } finally {
            setConnecting(false);
        }
    }

    if (section === "saved") {
        return (
            <SavedSection
                recent={recent}
                peerIds={peerIds}
                busy={busy}
                onToast={onToast}
                onChanged={onRecentChanged}
            />
        );
    }

    return (
        <Stack spacing={2.5}>
            <Paper sx={{ p: 2 }}>
                <Typography variant="overline" color="text.secondary">
                    Connect by address
                </Typography>
                <Typography variant="body2" color="text.secondary" sx={{ mt: 0.5, mb: 1.5 }}>
                    Read the address from the other machine's sidebar and type it here.
                </Typography>

                <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
                    <TextField
                        size="small"
                        fullWidth
                        label="Address"
                        placeholder="192.168.0.42"
                        value={host}
                        onChange={(e) => setHost(e.target.value)}
                        slotProps={{ htmlInput: { spellCheck: false, autoComplete: "off" } }}
                    />
                    <TextField
                        size="small"
                        label="Port"
                        placeholder="54321"
                        value={port}
                        onChange={(e) => setPort(e.target.value)}
                        onKeyDown={(e) => {
                            if (e.key === "Enter") connect();
                        }}
                        sx={{ width: 130 }}
                        slotProps={{ htmlInput: { inputMode: "numeric", autoComplete: "off" } }}
                    />
                    <Button
                        variant="contained"
                        disabled={busy || connecting}
                        onClick={connect}
                        sx={{ flexShrink: 0 }}
                    >
                        {connecting ? "Jumping…" : "Jump"}
                    </Button>
                </Stack>
            </Paper>
        </Stack>
    );
}
