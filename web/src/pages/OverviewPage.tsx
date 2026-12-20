import { useQuery } from '@tanstack/react-query';
import { ApiClient, ApiClientError } from '../api/client';
import { formatBytes, formatTimestamp } from '../utils/format';

type OverviewPageProps = {
  apiClient: ApiClient;
  enabled: boolean;
};

export function OverviewPage({ apiClient, enabled }: OverviewPageProps) {
  const query = useQuery({
    queryKey: ['admin', 'overview'],
    queryFn: ({ signal }) => apiClient.fetchOverview(signal),
    enabled,
    refetchInterval: enabled ? 60_000 : false,
    refetchIntervalInBackground: false,
  });

  if (!enabled) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <h2 className="text-lg font-semibold text-slate-900">Overview</h2>
        <p className="mt-2 text-sm text-slate-600">
          Connect to your private tailnet server to inspect verified backups and storage headroom.
        </p>
      </section>
    );
  }

  if (query.isPending) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <p className="text-sm text-slate-600">Loading private overview metrics…</p>
      </section>
    );
  }

  if (query.isError) {
    const err = query.error as ApiClientError | Error;
    return (
      <section className="rounded-xl border border-red-200 bg-red-50 p-6">
        <h2 className="text-lg font-semibold text-red-900">Overview metrics unavailable</h2>
        <p className="mt-2 text-sm text-red-800">{err.message}</p>
        <button
          type="button"
          onClick={() => void query.refetch()}
          className="mt-4 rounded-lg bg-red-900 px-4 py-2 text-sm font-medium text-white hover:bg-red-800"
        >
          Retry overview fetch
        </button>
      </section>
    );
  }

  const data = query.data;

  return (
    <section className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="text-lg font-semibold text-slate-900">Overview</h2>
          <p className="text-xs text-slate-500">Measured at {formatTimestamp(data.as_of)}</p>
        </div>
        <div className="flex items-center gap-3">
          <span
            className={`rounded-full px-3 py-1 text-xs font-semibold ${
              data.health === 'ready'
                ? 'bg-emerald-100 text-emerald-800'
                : 'bg-amber-100 text-amber-800'
            }`}
          >
            Service {data.health}
          </span>
          <button
            type="button"
            onClick={() => void query.refetch()}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50"
          >
            Refresh
          </button>
        </div>
      </div>

      <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
        <StatCard label="Verified unique images" value={String(data.verified_image_count)} />
        <StatCard
          label="Original bytes stored"
          value={formatBytes(data.original_bytes)}
          detail={`${data.original_bytes.toLocaleString()} bytes`}
        />
        <StatCard
          label="Effective headroom"
          value={formatBytes(data.effective_headroom_bytes)}
          detail={`${data.effective_headroom_bytes.toLocaleString()} bytes`}
        />
        <StatCard
          label="Registered devices"
          value={String(data.device_count)}
          detail={`Active within 24h: ${data.recent_device_count}`}
        />
      </div>

      <div className="rounded-xl border border-slate-200 bg-white p-5">
        <p className="text-xs font-semibold uppercase tracking-wide text-slate-500">
          Last confirmed backup
        </p>
        <p className="mt-1 text-base font-medium text-slate-900">
          {formatTimestamp(data.last_success_at, 'No backups yet')}
        </p>
      </div>
    </section>
  );
}

function StatCard({
  label,
  value,
  detail,
}: {
  label: string;
  value: string;
  detail?: string;
}) {
  return (
    <div className="rounded-xl border border-slate-200 bg-white p-5">
      <p className="text-xs font-semibold uppercase tracking-wide text-slate-500">{label}</p>
      <p className="mt-2 text-2xl font-bold text-slate-900">{value}</p>
      {detail ? <p className="mt-1 text-xs text-slate-500">{detail}</p> : null}
    </div>
  );
}
