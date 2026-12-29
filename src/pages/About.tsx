import { useEffect, useState } from "react";
import { Box, Button, Divider, Link, Paper, Stack, Typography } from "@mui/material";

import { Backend, Browser, type AboutInfo } from "../lib/backend";

const REPO = "https://github.com/zeet2020/portal";

/** Groups a hex fingerprint into fours so two can be compared by eye. */
function grouped(fp: string): string {
    return fp.match(/.{1,4}/g)?.join(" ") ?? fp;
}

function Row({ label, value, hint, mono }: { label: string; value: string; hint?: string; mono?: boolean }) {
    return (
        <Box sx={{ py: 1 }}>
            <Stack direction="row" spacing={2} sx={{ justifyContent: "space-between", alignItems: "baseline" }}>
                <Typography variant="body2">{label}</Typography>
                <Typography
                    variant="body2"
                    sx={mono ? { fontFamily: "monospace", textAlign: "right", wordBreak: "break-all" } : undefined}
                >
                    {value}
                </Typography>
            </Stack>
            {hint && (
                <Typography variant="caption" color="text.secondary">
                    {hint}
                </Typography>
            )}
        </Box>
    );
}

export function About() {
    const [info, setInfo] = useState<AboutInfo | null>(null);
    const [error, setError] = useState("");
    const [checking, setChecking] = useState(false);
    const [update, setUpdate] = useState<{ text: string; url?: string } | null>(null);

    useEffect(() => {
        Backend.About()
            .then(setInfo)
            .catch((err) => setError(String(err)));
    }, []);

    // Asked for by hand, so unlike the daily check it always answers.
    const checkNow = async () => {
        setChecking(true);
        try {
            const found = await Backend.CheckUpdate(true);
            setUpdate(
                found.available
                    ? { text: `${found.version} is available.`, url: found.url }
                    : { text: "You have the latest version." },
            );
        } catch (err) {
            setUpdate({ text: String(err) });
        } finally {
            setChecking(false);
        }
    };

    // "…" only while the call is in flight; a failure says so instead of
    // looking like it's still loading.
    const pending = error ? "unavailable" : "…";

    return (
        <Stack spacing={2.5}>
            <Paper sx={{ p: 2 }}>
                <Typography variant="overline" color="text.secondary">
                    About
                </Typography>
                <Typography variant="h6">Portal</Typography>
                <Typography variant="body2" color="text.secondary">
                    Share one keyboard and mouse across the computers on your network.
                </Typography>

                <Divider sx={{ my: 2 }} />

                {error && (
                    <Typography variant="caption" color="error" sx={{ display: "block" }}>
                        Could not read build details: {error}
                    </Typography>
                )}
                <Row label="Version" value={info?.version || pending} />
                <Stack direction="row" spacing={2} sx={{ alignItems: "center", pb: 1 }}>
                    <Button size="small" variant="outlined" disabled={checking} onClick={() => void checkNow()}>
                        {checking ? "Checking…" : "Check for updates"}
                    </Button>
                    <Typography variant="body2" role="status">
                        {!checking && update?.text}{" "}
                        {!checking && update?.url && (
                            <Link component="button" variant="body2" onClick={() => Browser.OpenURL(update.url!)}>
                                Download it
                            </Link>
                        )}
                    </Typography>
                </Stack>
                <Row
                    label="Protocol"
                    value={info ? String(info.protocol) : pending}
                    hint="Two machines can connect only when this number matches."
                />
                <Row
                    label="This machine's key"
                    value={info?.fingerprint ? grouped(info.fingerprint.slice(0, 32)) + " …" : pending}
                    mono
                    hint="Machines that have connected before remember this key and refuse a different one."
                />
                <Row label="Release control" value="Double-tap Right Ctrl, or Ctrl+Alt+Esc" />

                <Divider sx={{ my: 2 }} />

                <Link component="button" variant="body2" onClick={() => Browser.OpenURL(REPO)}>
                    Source and releases on GitHub
                </Link>
            </Paper>
        </Stack>
    );
}
