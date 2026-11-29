import { useQuery } from "@tanstack/react-query";
import { get } from "../api/client";
import type { Oversight, OversightProcess, OversightProblem } from "../api/types";
import { Card, ErrorBanner, Empty, PageHeader, SectionTitle, Skeleton, Stat } from "../components/ui";
import { ago, num } from "../lib/format";

/** Seconds as `45s`, `1m30s` or `1h30m`. */
function secs(value: number | null | undefined): string {
  if (value === null || value === undefined) return "-";
  const s = Math.max(0, Math.round(value));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, "0")}m`;
}

function ProcessRow({ p }: { p: OversightProcess }) {
  return (
    <tr className="border-t border-line align-top">
      <td className="py-2 pr-3 font-mono text-[12px] text-ink-2">{p.pid}</td>
      <td className="py-2 pr-3 text-[13px] text-ink-2">{secs(p.age_secs)}</td>
      <td className="py-2 pr-3 text-[13px] text-ink-2">{num(p.cpu_secs)}</td>
      <td className="py-2 pr-3 text-[13px] text-ink-2">{num(p.cpu_delta_secs)}</td>
      <td className="py-2 pr-3 text-[13px] text-ink-2">{secs(p.idle_secs)}</td>
      <td className="py-2 pr-3 text-[13px] text-ink">{p.task ?? p.worktree ?? "-"}</td>
      <td className="max-w-[28rem] break-all py-2 font-mono text-[12px] text-ink-3">{p.command}</td>
    </tr>
  );
}

function ProblemRow({ p }: { p: OversightProblem }) {
  return (
    <li className="flex items-start gap-2 py-2 text-[14px] text-ink">
      <span className="badge shrink-0">{p.kind}</span>
      <span className="min-w-0 break-words">{p.message}</span>
    </li>
  );
}

export function OversightPage() {
  const query = useQuery({
    queryKey: ["oversight"],
    queryFn: () => get<Oversight>("/oversight"),
    refetchInterval: 15_000,
  });

  if (query.isError) return <ErrorBanner error={query.error} onRetry={() => void query.refetch()} />;
  if (!query.data) return <Skeleton rows={6} />;
  const data = query.data;
  const entries = data.gpu_lock.entries;

  return (
    <div className="space-y-5">
      <PageHeader
        title="Oversight"
        eyebrow={<span>sampled {ago(new Date(data.generated_at_unix * 1000).toISOString())}</span>}
      />

      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Stat label="Agent processes" value={data.processes.length} />
        <Stat label="Problems" value={data.problems.length} tone={data.problems.length ? "failed" : undefined} />
        <Stat label="GPU lock queue" value={entries.length} hint={data.gpu_lock.present ? undefined : "queue directory missing"} />
        <Stat
          label="Lowest free disk"
          value={data.disks.length ? `${Math.min(...data.disks.map((d) => d.free_gb)).toFixed(1)} GB` : "-"}
        />
      </div>

      <Card title={`Problems (${data.problems.length})`}>
        {data.problems.length === 0 ? (
          <Empty title="Nothing flagged" />
        ) : (
          <ul className="divide-y divide-line">
            {data.problems.map((p) => (
              <ProblemRow key={p.key} p={p} />
            ))}
          </ul>
        )}
      </Card>

      <SectionTitle>GPU lock</SectionTitle>
      <Card>
        {entries.length === 0 ? (
          <Empty title="No one holds or waits for the GPU lock" />
        ) : (
          <ul className="divide-y divide-line text-[13px]">
            {entries.map((e) => (
              <li key={e.file} className="flex flex-wrap gap-x-4 gap-y-1 py-2">
                <span className="font-mono text-ink-2">pid {e.pid}</span>
                <span className="text-ink">{e.state}</span>
                <span className="text-ink-2">{e.alive ? "alive" : "gone"}</span>
                <span className="text-ink-2">waited {secs(e.waited_secs)}</span>
                <span className="text-ink-2">log idle {secs(e.log_idle_secs)}</span>
                <span className="min-w-0 break-all font-mono text-ink-3">{e.run}</span>
              </li>
            ))}
          </ul>
        )}
      </Card>

      <SectionTitle>Agent processes</SectionTitle>
      <Card bodyClass="overflow-x-auto p-4">
        {data.processes.length === 0 ? (
          <Empty title="No agent processes" />
        ) : (
          <table className="w-full text-left">
            <thead>
              <tr className="text-[12px] uppercase tracking-wide text-ink-3">
                <th className="pb-2 pr-3 font-medium">PID</th>
                <th className="pb-2 pr-3 font-medium">Age</th>
                <th className="pb-2 pr-3 font-medium">CPU s</th>
                <th className="pb-2 pr-3 font-medium">Delta s</th>
                <th className="pb-2 pr-3 font-medium">Idle</th>
                <th className="pb-2 pr-3 font-medium">Task</th>
                <th className="pb-2 font-medium">Command</th>
              </tr>
            </thead>
            <tbody>
              {data.processes.map((p) => (
                <ProcessRow key={p.pid} p={p} />
              ))}
            </tbody>
          </table>
        )}
      </Card>

      <SectionTitle>Disks</SectionTitle>
      <Card>
        <ul className="divide-y divide-line text-[14px]">
          {data.disks.map((d) => (
            <li key={d.drive} className="flex justify-between py-2">
              <span className="text-ink">{d.drive}</span>
              <span className="text-ink-2">
                {d.free_gb.toFixed(1)} GB free of {d.total_gb.toFixed(1)} GB
              </span>
            </li>
          ))}
        </ul>
      </Card>
    </div>
  );
}
