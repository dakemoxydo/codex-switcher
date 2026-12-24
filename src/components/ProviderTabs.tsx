import { useState } from "react";
import type { ProviderTab } from "../types";
import { PROVIDER_LABELS, PROVIDER_TABS } from "../lib/providers";
import codex from "../assets/providers/codex-color.svg";
import claude from "../assets/providers/claudecode-color.svg";
import antigravity from "../assets/providers/antigravity-color.svg";
import "./providers.css";

const icons = { codex, claude, antigravity };

export function ProviderMark({ active }: { active: ProviderTab }) {
  const [replay, setReplay] = useState(0);
  return (
    <button
      type="button"
      className="provider-mark"
      title={`${PROVIDER_LABELS[active]} · Replay animation`}
      onClick={() => setReplay(n => n + 1)}
    >
      <img key={active + replay} src={icons[active]} alt={PROVIDER_LABELS[active]} />
    </button>
  );
}

export function ProviderTabs({ active, onSelect }: {
  active: ProviderTab;
  onSelect: (provider: ProviderTab) => void;
}) {
  const [replay, setReplay] = useState(0);
  return (
    <nav className="provider-tabs" aria-label="Provider">
      <i aria-hidden="true" style={{ transform: `translateX(${PROVIDER_TABS.indexOf(active) * 100}%)` }}>
        <span key={active + replay} />
      </i>
      {PROVIDER_TABS.map(tab => (
        <button
          key={tab}
          data-icon={tab}
          type="button"
          aria-label={PROVIDER_LABELS[tab]}
          aria-pressed={tab === active}
          onClick={() => {
            if (tab === active) setReplay(n => n + 1);
            onSelect(tab);
          }}
        >
          <img key={tab === active ? replay : -1} src={icons[tab]} alt="" />
          {PROVIDER_LABELS[tab]}
        </button>
      ))}
    </nav>
  );
}
