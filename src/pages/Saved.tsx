import { useState } from "react";
import {
    Box,
    Button,
    Chip,
    CircularProgress,
    Divider,
    IconButton,
    List,
    ListItem,
    ListItemText,
    Paper,
    Stack,
    Tooltip,
    Typography,
} from "@mui/material";
import ComputerIcon from "@mui/icons-material/Computer";
import DeleteIcon from "@mui/icons-material/Delete";

import { Backend } from "../lib/backend";
import { osLabel, type RecentPeer } from "../types";

type Props = {
    recent: RecentPeer[];
    peerIds: Set<string>; // instance ids currently discoverable
    busy: boolean;
    onToast: (msg: string) => void;
    onChanged: () => void;
};

/** Renders "2 minutes ago" style text, falling back to the raw date. */
function since(iso: string): string {
    const then = Date.parse(iso);
    if (Number.isNaN(then)) return "";
    const mins = Math.floor((Date.now() - then) / 60000);
    if (mins < 1) return "just now";
    if (mins < 60) return `${mins} min ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours} h ago`;
    const days = Math.floor(hours / 24);
    if (days < 30) return `${days} d ago`;
    return new Date(then).toLocaleDateString();
}

/**
 * SavedSection lists machines reached by typed address before, so the
 * address doesn't have to be remembered or written down. Discovered
 * machines aren't listed here — they reappear in Machines by themselves.
 */
export function SavedSection({ recent, peerIds, busy, onToast, onChanged }: Props) {
    const [connectingKey, setConnectingKey] = useState<string | null>(null);

    async function connect(entry: RecentPeer) {
        setConnectingKey(entry.key);
        try {
            await Backend.ConnectRecent(entry.key);
        } catch {
            // Reported at the top of the page by the backend's error event.
        } finally {
            setConnectingKey(null);
        }
    }

    async function forget(entry: RecentPeer) {
        try {
            await Backend.ForgetRecent(entry.key);
            onChanged();
        } catch (err) {
            onToast(`Could not remove ${entry.name}: ${err}`);
        }
    }

    return (
        <Paper>
            <Stack direction="row" spacing={1.5} sx={{ alignItems: "center", px: 2, pt: 2 }}>
                <Typography variant="overline" color="text.secondary">
                    Saved connections
                </Typography>
                <Chip size="small" label={recent.length} />
            </Stack>

            {recent.length === 0 ? (
                <Typography variant="body2" color="text.secondary" sx={{ p: 2 }}>
                    Nothing saved yet. Machines you reach by typing an address are
                    remembered here for one-click reconnection.
                </Typography>
            ) : (
                <List disablePadding>
                    {recent.map((entry, i) => {
                        const online = entry.instanceId !== "" && peerIds.has(entry.instanceId);
                        return (
                            <Box key={entry.key}>
                                {i > 0 && <Divider component="li" />}
                                <ListItem
                                    secondaryAction={
                                        <Stack direction="row" spacing={0.5} sx={{ alignItems: "center" }}>
                                            <Button
                                                variant="contained"
                                                size="small"
                                                disabled={busy || connectingKey === entry.key}
                                                startIcon={
                                                    connectingKey === entry.key ? (
                                                        <CircularProgress size={14} color="inherit" />
                                                    ) : undefined
                                                }
                                                onClick={() => connect(entry)}
                                            >
                                                {connectingKey === entry.key ? "Jumping…" : "Jump to"}
                                            </Button>
                                            <Tooltip title="Forget this machine and its saved key">
                                                <IconButton size="small" onClick={() => forget(entry)}>
                                                    <DeleteIcon fontSize="small" />
                                                </IconButton>
                                            </Tooltip>
                                        </Stack>
                                    }
                                >
                                    <ComputerIcon sx={{ mr: 1.5, color: online ? "success.main" : "text.secondary" }} />
                                    <ListItemText
                                        primary={
                                            <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
                                                <span>{entry.name}</span>
                                                {online && (
                                                    <Chip size="small" color="success" variant="outlined" label="online" />
                                                )}
                                            </Stack>
                                        }
                                        secondary={
                                            `${osLabel(entry.os)} · ${entry.host}:${entry.port}` +
                                            (since(entry.lastConnected) ? ` · ${since(entry.lastConnected)}` : "")
                                        }
                                    />
                                </ListItem>
                            </Box>
                        );
                    })}
                </List>
            )}
        </Paper>
    );
}
