import { Box, LinearProgress, Paper, Stack, Typography } from "@mui/material";
import CheckCircleIcon from "@mui/icons-material/CheckCircle";
import DownloadIcon from "@mui/icons-material/Download";
import ErrorOutlineIcon from "@mui/icons-material/ErrorOutlineOutlined";
import UploadIcon from "@mui/icons-material/Upload";

import { humanSize, type TransferStatus } from "../types";

/**
 * TransferCard reports one transfer, in whichever direction. Both can be live
 * at once — receiving a file while sending another — so each gets its own.
 *
 * It carries the outcome too: a finished transfer says so here and then retires
 * (see OUTCOME_LINGER_MS in App), rather than surfacing elsewhere as a toast.
 */
export function TransferCard({ status }: { status: TransferStatus }) {
    const sending = status.direction === "send";
    const waiting = status.phase === "waiting";
    const done = status.phase === "done";
    const failed = status.phase === "failed";
    const finished = done || failed;

    // Nothing to measure against while waiting for the far end to accept, nor
    // when the sender never declared a size.
    const measurable = !waiting && !finished && status.total > 0;
    const percent = measurable ? Math.min(100, (status.done / status.total) * 100) : 0;

    let icon = sending ? <UploadIcon fontSize="small" color="primary" /> : <DownloadIcon fontSize="small" color="primary" />;
    if (done) icon = <CheckCircleIcon fontSize="small" color="success" />;
    if (failed) icon = <ErrorOutlineIcon fontSize="small" color="error" />;

    function subtitle() {
        if (finished) return status.message;
        if (waiting) return `Waiting for ${status.peer} to accept…`;
        return `${sending ? "Sending to" : "Receiving from"} ${status.peer}`;
    }

    return (
        <Paper
            variant="outlined"
            sx={{
                p: 2,
                mb: 2.5,
                borderColor: failed ? "error.main" : done ? "success.main" : "divider",
            }}
        >
            <Stack direction="row" spacing={1.5} sx={{ alignItems: "center", mb: finished ? 0 : 1 }}>
                {icon}
                <Box sx={{ minWidth: 0, flexGrow: 1 }}>
                    <Typography
                        sx={{
                            fontWeight: 600,
                            overflow: "hidden",
                            textOverflow: "ellipsis",
                            whiteSpace: "nowrap",
                        }}
                    >
                        {status.name}
                    </Typography>
                    <Typography
                        variant="caption"
                        color={failed ? "error.main" : "text.secondary"}
                        sx={{ display: "block", overflowWrap: "anywhere" }}
                    >
                        {subtitle()}
                        {!finished && status.count > 1 && ` · ${status.index} of ${status.count}`}
                    </Typography>
                </Box>
                {!finished && (
                    <Typography
                        variant="caption"
                        color="text.secondary"
                        sx={{ flexShrink: 0, fontVariantNumeric: "tabular-nums" }}
                    >
                        {measurable
                            ? `${humanSize(status.done)} of ${humanSize(status.total)}`
                            : humanSize(status.done)}
                    </Typography>
                )}
            </Stack>

            {!finished && (
                <LinearProgress
                    variant={measurable ? "determinate" : "indeterminate"}
                    value={percent}
                    sx={{ borderRadius: 1 }}
                />
            )}
        </Paper>
    );
}
