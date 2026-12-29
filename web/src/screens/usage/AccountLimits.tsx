// How much of each worker's account is used, above the cost of its tasks.

import { useCallback, useEffect, useState } from "react";
import { broker } from "@/bridge/client";
import type { ProfileUsage } from "@/bridge/types";
import { Card, Section } from "@/components/primitives/Page";
import {
  accountRoom,
  canReadAgain,
  compareRoom,
  hasLimitData,
  limitsOf,
  oldReadingAge,
  standingFailures,
  type Limit,
} from "@/domain/limits";
import { spokenAge } from "@/ui/time";

const CLOCK_TICK_MS = 60_000;

/** The current time, moving on while the page stays open so a reset or an age never freezes. */
function useNow(): Date {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const timer = setInterval(() => setNow(new Date()), CLOCK_TICK_MS);
    return () => clearInterval(timer);
  }, []);
  return now;
}

export function AccountLimits() {
  const [accounts, setAccounts] = useState<ProfileUsage[]>();
  const [labels, setLabels] = useState<ReadonlyMap<string, string>>(new Map());
  const [failed, setFailed] = useState(false);
  const [reading, setReading] = useState(true);
  const now = useNow();

  const read = useCallback(async (refresh: boolean) => {
    setReading(true);
    const result = await broker.providerUsage(refresh);
    setFailed(!result.ok);
    if (result.ok) setAccounts(result.value);
    setReading(false);
    return result.ok ? result.value : [];
  }, []);

  useEffect(() => {
    let disposed = false;
    void broker.summary({ compact: true, limit: 1 }).then((result) => {
      if (result.ok) setLabels(new Map(result.value.profiles.map((profile) => [profile.id, profile.label])));
    });
    // The last reading shows at once; an old one is then read again.
    void read(false).then((rows) => {
      if (!disposed && rows.some((row) => canReadAgain(row, new Date()))) void read(true);
    });
    return () => {
      disposed = true;
    };
  }, [read]);

  const labelOf = (account: ProfileUsage) => labels.get(account.profile) ?? account.profile;
  const measured = (accounts ?? []).filter(hasLimitData).sort((a, b) => compareAccounts(a, b, now));
  const unmeasured = (accounts ?? []).filter((account) => !hasLimitData(account));

  return (
    <Section
      title="Account limits"
      actions={
        <button className="settings-button" type="button" disabled={reading} onClick={() => void read(true)}>
          {reading ? "Checking…" : "Refresh"}
        </button>
      }
    >
      <div className="usage-limits" aria-busy={reading}>
        {failed && (
          <p role="alert">
            {accounts ? "Couldn't check again. These are the last limits Oga read." : "Couldn't load account limits. Select Refresh to try again."}
          </p>
        )}
        {!accounts && reading && <p className="usage-muted" role="status">Checking account limits…</p>}
        {accounts?.length === 0 && <p className="usage-muted">No worker is turned on. Turn one on in Settings.</p>}
        {measured.length > 0 && (
          <div className="usage-limit-cards">
            {measured.map((account) => (
              <LimitCard key={account.profile} account={account} label={labelOf(account)} now={now} />
            ))}
          </div>
        )}
        {unmeasured.length > 0 && (
          <p className="usage-muted">No limit data for {listFormatter.format(unmeasured.map(labelOf))}.</p>
        )}
      </div>
    </Section>
  );
}

const listFormatter = new Intl.ListFormat("en", { type: "disjunction" });

function compareAccounts(a: ProfileUsage, b: ProfileUsage, now: Date): number {
  const [roomA, roomB] = [accountRoom(a, now), accountRoom(b, now)];
  return compareRoom(roomA.room, roomB.room) || (roomA.usedPercent ?? 0) - (roomB.usedPercent ?? 0);
}

function LimitCard({ account, label, now }: { account: ProfileUsage; label: string; now: Date }) {
  const age = oldReadingAge(account.observedAt, now);
  return (
    <Card className="usage-limit-card">
      <div className="usage-limit-heading">
        <h4>{label}</h4>
        {age && <span className="usage-muted">Checked {age}</span>}
      </div>
      {limitsOf(account, now).map((limit, index) => (
        <LimitRow key={index} limit={limit} worker={label} />
      ))}
      {standingFailures(account, now).map((failure) => (
        <p key={failure.model ?? ""} className="usage-muted">
          Last task{failure.model ? ` with ${failure.model}` : ""} failed {spokenAge(new Date(failure.failedAt), now)}
        </p>
      ))}
    </Card>
  );
}

function LimitRow({ limit, worker }: { limit: Limit; worker: string }) {
  if (limit.hasReset) {
    return <p className="usage-muted">{limit.name} · has reset since this check</p>;
  }
  const reading = [
    `${limit.usedPercent}% used`,
    limit.room === "almostFull" && "almost full",
    limit.room === "full" && "full",
    limit.resets && `resets ${limit.resets}`,
  ].filter(Boolean);
  const filled = Math.min(Math.max(limit.usedPercent, 0), 100);
  return (
    <div className="usage-limit">
      <p>{[limit.name, ...reading].join(" · ")}</p>
      <div
        className="usage-bar-track"
        role="meter"
        aria-label={`${worker}, ${limit.name}`}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={filled}
        aria-valuetext={reading.join(", ")}
      >
        <span className="usage-bar-fill" data-room={limit.room} style={{ width: `${filled}%` }} />
      </div>
    </div>
  );
}
