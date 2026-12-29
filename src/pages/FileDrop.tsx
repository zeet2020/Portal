import { useMemo, useState } from "react";
import {
    Alert,
    Box,
    Button,
    Chip,
    CircularProgress,
    Divider,
    IconButton,
    List,
    ListItem,
    ListItemText,
    MenuItem,
    Paper,
    Stack,
    TextField,
    Typography,
} from "@mui/material";
import ClearIcon from "@mui/icons-material/Clear";
import InsertDriveFileIcon from "@mui/icons-material/InsertDriveFile";

import { Backend } from "../lib/backend";
import { baseName, osLabel, type Peer, type RecentPeer } from "../types";

type Props = {
    staged: string[];
    setStaged: (paths: string[]) => void;
    peers: Peer[];
    recent: RecentPeer[];
    /**
     * A transfer is in flight in either direction, as reported by the backend
     * — so it covers a whole outgoing batch, and an incoming file too.
     */
    busy: boolean;
    onToast: (msg: string) => void;
};

/**
 * FileDrop sends files to another machine, independently of any control
 * session — the two never overlap, because while controlling, this machine's
 * mouse is captured and nothing can be dragged onto its own window.
 *
 * Two steps, in the order the sentence goes: pick the files, then pick where
 * they're going.
 */
export function FileDrop({ staged, setStaged, peers, recent, busy, onToast }: Props) {
    const [target, setTarget] = useState("");
    // Covers the gap between clicking Send and the first progress event; from
    // then on `busy` (the backend's own view) is what matters.
    const [submitting, setSubmitting] = useState(false);
    const frozen = busy || submitting;

    // Discovered machines first, then saved ones that aren't already listed
    // live — a saved entry still reaches a machine discovery can't see.
    const targets = useMemo(() => {
        const live = peers.map((p) => ({
            key: p.instanceId,
            label: p.name,
            detail: `${osLabel(p.os)} · ${p.host}:${p.port}`,
        }));
        const liveIds = new Set(peers.map((p) => p.instanceId));
        const saved = recent
            .filter((r) => !liveIds.has(r.instanceId))
            .map((r) => ({
                key: r.key,
                label: r.name,
                detail: `saved · ${r.host}:${r.port}`,
            }));
        return [...live, ...saved];
    }, [peers, recent]);

    async function choose(select: () => Promise<string[]>) {
        try {
            const picked = await select();
            if (picked.length > 0) setStaged([...staged, ...picked]);
        } catch (err) {
            onToast(`Could not open the file picker: ${err}`);
        }
    }

    async function send() {
        if (staged.length === 0 || !target) return;
        setSubmitting(true);
        try {
            await Backend.SendFiles(target, staged);
            setStaged([]);
        } catch {
            // The transfer card reports the outcome and the log has the detail;
            // toasting would say it twice, in a worse place. The staged list
            // survives so a retry doesn't mean picking everything again.
        } finally {
            setSubmitting(false);
        }
    }

    return (
        // Frozen while any transfer is in flight: re-targeting mid-batch would
        // describe something other than what is going out, and a machine busy
        // receiving shouldn't start a send on top of it. inert also drops it
        // from the tab order and the accessibility tree; pointer-events:none
        // stops clicks on a page that can't act on it.
        <Stack
            spacing={2.5}
            inert={frozen}
            sx={{ opacity: frozen ? 0.6 : 1, pointerEvents: frozen ? "none" : "auto" }}
        >
            {/* data-file-drop-target is what lib/backend.ts looks for: without
                one on screen, dropped files are ignored. */}
            <Paper
                data-file-drop-target
                sx={{
                    p: 4,
                    textAlign: "center",
                    border: "1px dashed",
                    borderColor: "divider",
                    transition: "border-color .15s, background-color .15s",
                    "&.file-drop-target-active": {
                        borderColor: "primary.main",
                        bgcolor: "action.hover",
                    },
                }}
            >
                <Typography variant="body2" color="text.secondary">
                    Drop files or folders here
                </Typography>
                <Typography variant="caption" color="text.secondary" sx={{ display: "block", mb: 1.5 }}>
                    A folder arrives complete, with everything inside it.
                </Typography>
                <Stack direction="row" spacing={1} sx={{ justifyContent: "center" }}>
                    <Button variant="outlined" size="small" onClick={() => choose(Backend.SelectFiles)}>
                        Choose files…
                    </Button>
                    <Button variant="outlined" size="small" onClick={() => choose(Backend.SelectFolders)}>
                        Choose folder…
                    </Button>
                </Stack>
            </Paper>

            {staged.length > 0 && (
                <Paper>
                    <Stack direction="row" spacing={1.5} sx={{ alignItems: "center", px: 2, pt: 2 }}>
                        <Typography variant="overline" color="text.secondary">
                            Ready to send
                        </Typography>
                        <Chip size="small" label={staged.length} />
                        <Box sx={{ flexGrow: 1 }} />
                        <Button size="small" color="inherit" onClick={() => setStaged([])}>
                            Clear
                        </Button>
                    </Stack>

                    <List disablePadding sx={{ maxHeight: 220, overflowY: "auto" }}>
                        {staged.map((path, i) => (
                            <Box key={path}>
                                {i > 0 && <Divider component="li" />}
                                <ListItem
                                    secondaryAction={
                                        <IconButton
                                            size="small"
                                            aria-label={`Remove ${baseName(path)}`}
                                            onClick={() => setStaged(staged.filter((p) => p !== path))}
                                        >
                                            <ClearIcon fontSize="small" />
                                        </IconButton>
                                    }
                                >
                                    <InsertDriveFileIcon sx={{ mr: 1.5, color: "text.secondary" }} />
                                    <ListItemText
                                        primary={baseName(path)}
                                        secondary={path}
                                        slotProps={{
                                            secondary: {
                                                sx: {
                                                    overflow: "hidden",
                                                    textOverflow: "ellipsis",
                                                    whiteSpace: "nowrap",
                                                },
                                            },
                                        }}
                                    />
                                </ListItem>
                            </Box>
                        ))}
                    </List>

                    <Divider />
                    <Stack direction="row" spacing={1} sx={{ alignItems: "center", p: 2 }}>
                        <TextField
                            select
                            size="small"
                            fullWidth
                            label="Send to"
                            value={target}
                            disabled={targets.length === 0}
                            onChange={(e) => setTarget(e.target.value)}
                        >
                            {targets.map((t) => (
                                <MenuItem key={t.key} value={t.key}>
                                    {t.label} — {t.detail}
                                </MenuItem>
                            ))}
                        </TextField>
                        <Button
                            variant="contained"
                            disabled={!target || frozen}
                            onClick={send}
                            startIcon={frozen ? <CircularProgress size={14} color="inherit" /> : undefined}
                            sx={{ flexShrink: 0 }}
                        >
                            {frozen ? "Sending…" : "Send"}
                        </Button>
                    </Stack>
                </Paper>
            )}

            {targets.length === 0 && (
                <Alert severity="info" variant="outlined">
                    <Typography variant="body2">Nowhere to send yet</Typography>
                    <Typography variant="caption" color="text.secondary">
                        No machines found and none saved. Start Portal on another computer, or
                        connect to one by address first.
                    </Typography>
                </Alert>
            )}

            {/* Sending waits on the far end unless it has auto-accept on, and a
                machine nobody is at will never answer. Worth saying once. */}
            {staged.length > 0 && (
                <Typography variant="caption" color="text.secondary">
                    Unless the other machine auto-accepts, someone there has to accept the
                    transfer within a minute.
                </Typography>
            )}
        </Stack>
    );
}
