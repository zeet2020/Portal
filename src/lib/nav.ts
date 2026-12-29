// Nav mirrors the two-level sidebar: `view` is the rail section, and the
// per-view field is the item selected inside it. Keeping them in one object
// means the second column and the content area can never disagree.
//
// Machines and File drop have no second column — each is a single page.
export type View = "machines" | "manual" | "files" | "settings";

export type ManualSection = "connect" | "saved";
export type SettingsSection = "general" | "transfers" | "security" | "logs" | "about";

export type Nav = {
    view: View;
    manual?: ManualSection;
    settings?: SettingsSection;
};

export const DEFAULT_NAV: Nav = { view: "machines" };
