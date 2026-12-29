import { useState } from "react";
import {
    Box,
    Button,
    Chip,
    CircularProgress,
    Divider,
    List,
    ListItem,
    ListItemText,
    Paper,
    Stack,
    Tooltip,
    Typography,
} from "@mui/material";
import ComputerIcon from "@mui/icons-material/Computer";
import RefreshIcon from "@mui/icons-material/Refresh";

import { Backend } from "../lib/backend";
import { osLabel, type Peer } from "../types";

type Props = {
    peers: Peer[];
    busy: boolean;
    discoveryEnabled: boolean;
};

/** How long the Refresh button stays busy — long enough for replies to land. */
const REFRESH_SETTLE_MS = 2000;

/** Machines is the home page: whatever the network scan can see right now. */
export function Machines({ peers, busy, discoveryEnabled }: Props) {
    const [connectingId, setConnectingId] = useState<string | null>(null);
    const [refreshing, setRefreshing] = useState(false);

    // Answers arrive as device:add events, not as a result, so there is
    // nothing to await. Holding the button briefly is what makes a click that
    // changes nothing still register as having done something.
    async function refresh() {
        setRefreshing(true);
        try {
            await Backend.RefreshDevices();
        } catch (err) {
            console.error("RefreshDevices failed:", err);
        }
        setTimeout(() => setRefreshing(false), REFRESH_SETTLE_MS);
    }

    async function connect(peer: Peer) {
        setConnectingId(peer.instanceId);
        try {
            await Backend.Connect(peer.instanceId);
        } catch {
            // Reported at the top of the page by the backend's own error
            // event, already phrased for a person, with the detail in Logs.
            // Repeating it here would say the same thing twice.
        } finally {
            setConnectingId(null);
        }
    }

    return (
        <Stack spacing={2.5}>
            <Paper>
                <Stack direction="row" spacing={1.5} sx={{ alignItems: "center", px: 2, pt: 2 }}>
                    <Typography variant="overline" color="text.secondary">
                        Available machines
                    </Typography>
                    <Chip size="small" label={peers.length} />
                    <Box sx={{ flexGrow: 1 }} />
                    <Tooltip
                        title={
                            discoveryEnabled
                                ? "Ask the network again now"
                                : "Discovery is off"
                        }
                    >
                        {/* Wrapped: a disabled button fires no events, so the
                            tooltip explaining why would never show. */}
                        <span>
                            <Button
                                size="small"
                                color="inherit"
                                disabled={!discoveryEnabled || refreshing}
                                onClick={refresh}
                                startIcon={
                                    refreshing ? (
                                        <CircularProgress size={14} color="inherit" />
                                    ) : (
                                        <RefreshIcon fontSize="small" />
                                    )
                                }
                            >
                                {refreshing ? "Looking…" : "Refresh"}
                            </Button>
                        </span>
                    </Tooltip>
                </Stack>

                {peers.length === 0 ? (
                    <Typography variant="body2" color="text.secondary" sx={{ p: 2 }}>
                        {discoveryEnabled
                            ? "No other machines found yet. Start Portal on another computer."
                            : "Discovery is off. Use “Connect by address”, or re-enable discovery in Settings."}
                    </Typography>
                ) : (
                    <List disablePadding>
                        {peers.map((peer, i) => (
                            <Box key={peer.instanceId}>
                                {i > 0 && <Divider component="li" />}
                                <ListItem
                                    secondaryAction={
                                        <Button
                                            variant="contained"
                                            size="small"
                                            disabled={busy || connectingId === peer.instanceId}
                                            startIcon={
                                                connectingId === peer.instanceId ? (
                                                    <CircularProgress size={14} color="inherit" />
                                                ) : undefined
                                            }
                                            onClick={() => connect(peer)}
                                        >
                                            {connectingId === peer.instanceId ? "Jumping…" : "Jump to"}
                                        </Button>
                                    }
                                >
                                    <ComputerIcon sx={{ mr: 1.5, color: "text.secondary" }} />
                                    <ListItemText
                                        primary={peer.name}
                                        secondary={`${osLabel(peer.os)} · ${peer.host}:${peer.port}`}
                                    />
                                </ListItem>
                            </Box>
                        ))}
                    </List>
                )}
            </Paper>
        </Stack>
    );
}
