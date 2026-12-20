import { useEffect, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ApiClient, ApiClientError, MAX_FILE_BYTES_CAP } from '../api/client';
import type { SettingsDto } from '../api/types';
import { formatBytes, formatTimestamp } from '../utils/format';

type StoragePageProps = {
  apiClient: ApiClient;
  enabled: boolean;
};

const MIN_MVP_RESERVE_BYTES = 4_000_000_000;

export function StoragePage({ apiClient, enabled }: StoragePageProps) {
  const queryClient = useQueryClient();

  const storageQuery = useQuery({
    queryKey: ['admin', 'storage'],
    queryFn: ({ signal }) => apiClient.fetchStorage(signal),
    enabled,
    refetchInterval: enabled ? 60_000 : false,
    refetchIntervalInBackground: false,
  });

  const settingsQuery = useQuery({
    queryKey: ['admin', 'settings'],
    queryFn: ({ signal }) => apiClient.fetchSettings(signal),
    enabled,
  });

  const [quotaBytesStr, setQuotaBytesStr] = useState('');
  const [reserveBytesStr, setReserveBytesStr] = useState('');
  const [maxFileBytesStr, setMaxFileBytesStr] = useState('');
  const [accepting, setAccepting] = useState(true);
  const [formVersion, setFormVersion] = useState<number>(1);
  const [formNotice, setFormNotice] = useState<string | null>(null);
  const [formError, setFormError] = useState<string | null>(null);

  useEffect(() => {
    const s = settingsQuery.data;
    if (!s) return;
    setQuotaBytesStr(String(s.quota_bytes));
    setReserveBytesStr(String(s.reserve_bytes));
    setMaxFileBytesStr(String(s.max_file_bytes));
    setAccepting(s.accepting);
    setFormVersion(s.version);
  }, [settingsQuery.data]);

  const updateMutation = useMutation({
    mutationFn: (payload: SettingsDto) => apiClient.updateSettings(payload),
    onSuccess: updated => {
      setFormError(null);
      setFormNotice(`Saved policy version ${updated.version}.`);
      queryClient.setQueryData(['admin', 'settings'], updated);
      void queryClient.invalidateQueries({ queryKey: ['admin', 'storage'] });
    },
    onError: async err => {
      setFormNotice(null);
      if (err instanceof ApiClientError && err.status === 409) {
        const refreshed = await settingsQuery.refetch();
        if (refreshed.data) {
          setQuotaBytesStr(String(refreshed.data.quota_bytes));
          setReserveBytesStr(String(refreshed.data.reserve_bytes));
          setMaxFileBytesStr(String(refreshed.data.max_file_bytes));
          setAccepting(refreshed.data.accepting);
          setFormVersion(refreshed.data.version);
          setFormError(
            `Settings changed on server; reloaded version ${refreshed.data.version}. Review values and submit again.`,
          );
          return;
        }
      }
      setFormError(err instanceof Error ? err.message : 'Unable to save settings');
    },
  });

  if (!enabled) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <h2 className="text-lg font-semibold text-slate-900">Storage & Settings</h2>
        <p className="mt-2 text-sm text-slate-600">
          Connect to your private tailnet server to inspect disk headroom and intake policy.
        </p>
      </section>
    );
  }

  const handleSave = (e: React.FormEvent) => {
    e.preventDefault();
    setFormNotice(null);
    setFormError(null);

    const quota = Number.parseInt(quotaBytesStr.trim(), 10);
    const reserve = Number.parseInt(reserveBytesStr.trim(), 10);
    const maxFile = Number.parseInt(maxFileBytesStr.trim(), 10);

    if (!Number.isSafeInteger(quota) || quota <= 0) {
      setFormError('Quota bytes must be a positive integer.');
      return;
    }
    if (!Number.isSafeInteger(reserve) || reserve < MIN_MVP_RESERVE_BYTES) {
      setFormError(`Reserve bytes must be at least ${MIN_MVP_RESERVE_BYTES.toLocaleString()} bytes (4 GB floor).`);
      return;
    }
    if (!Number.isSafeInteger(maxFile) || maxFile < 1 || maxFile > MAX_FILE_BYTES_CAP || maxFile > quota) {
      setFormError(`Max file bytes must be between 1 and ${MAX_FILE_BYTES_CAP.toLocaleString()} and <= quota.`);
      return;
    }
    if (storageQuery.data && quota + reserve > storageQuery.data.total_bytes) {
      setFormError('Quota + reserve cannot exceed total filesystem size.');
      return;
    }

    updateMutation.mutate({
      quota_bytes: quota,
      reserve_bytes: reserve,
      max_file_bytes: maxFile,
      accepting,
      version: formVersion,
    });
  };

  return (
    <section className="space-y-6">
      <div className="rounded-xl border border-slate-200 bg-white p-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="text-lg font-semibold text-slate-900">Filesystem & Quota Status</h2>
            {storageQuery.data ? (
              <p className="text-xs text-slate-500">
                Measured at {formatTimestamp(storageQuery.data.measured_at)}
              </p>
            ) : null}
          </div>
          <button
            type="button"
            onClick={() => void storageQuery.refetch()}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700"
          >
            Refresh
          </button>
        </div>

        {storageQuery.isPending ? (
          <p className="mt-4 text-sm text-slate-600">Measuring storage capacity…</p>
        ) : storageQuery.isError ? (
          <p className="mt-4 rounded-lg bg-red-50 px-3 py-2 text-sm text-red-800">
            Storage metrics unavailable: {(storageQuery.error as Error).message}
          </p>
        ) : (
          <div className="mt-4 space-y-4">
            <div className="flex flex-wrap gap-2">
              <span
                className={`rounded-full px-3 py-1 text-xs font-semibold ${
                  storageQuery.data.accepting
                    ? 'bg-emerald-100 text-emerald-800'
                    : 'bg-amber-100 text-amber-900'
                }`}
              >
                Effective intake: {storageQuery.data.accepting ? 'Accepting' : `Held (${storageQuery.data.reason})`}
              </span>
              <span className="rounded-full bg-slate-100 px-3 py-1 text-xs font-medium text-slate-700">
                Owner switch: {storageQuery.data.owner_accepting ? 'Enabled' : 'Paused'}
              </span>
            </div>

            {storageQuery.data.reason !== 'ok' ? (
              <p className="rounded-lg bg-amber-50 px-3 py-2 text-sm text-amber-950">
                Intake is currently held with reason <code>{storageQuery.data.reason}</code>. Existing stored originals
                and downloads remain intact.
              </p>
            ) : null}

            <dl className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 text-sm">
              <Metric label="Filesystem total" value={formatBytes(storageQuery.data.total_bytes)} raw={storageQuery.data.total_bytes} />
              <Metric label="Filesystem available" value={formatBytes(storageQuery.data.available_bytes)} raw={storageQuery.data.available_bytes} />
              <Metric label="Effective headroom" value={formatBytes(storageQuery.data.effective_headroom_bytes)} raw={storageQuery.data.effective_headroom_bytes} />
              <Metric label="Originals used" value={formatBytes(storageQuery.data.original_bytes)} raw={storageQuery.data.original_bytes} />
              <Metric label="Preview cache + temp" value={formatBytes(storageQuery.data.preview_bytes + storageQuery.data.temp_bytes)} raw={storageQuery.data.preview_bytes + storageQuery.data.temp_bytes} />
              <Metric label="Configured quota / reserve" value={`${formatBytes(storageQuery.data.quota_bytes)} / ${formatBytes(storageQuery.data.reserve_bytes)}`} />
            </dl>
          </div>
        )}
      </div>

      <form onSubmit={handleSave} className="rounded-xl border border-slate-200 bg-white p-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="text-base font-semibold text-slate-900">Intake Policy Settings</h3>
          <span className="rounded bg-slate-100 px-2.5 py-1 text-xs font-medium text-slate-700">
            Policy version {formVersion}
          </span>
        </div>

        {settingsQuery.isPending ? (
          <p className="mt-3 text-sm text-slate-600">Loading settings…</p>
        ) : settingsQuery.isError ? (
          <p className="mt-3 rounded-lg bg-red-50 px-3 py-2 text-sm text-red-800">
            Settings unavailable: {(settingsQuery.error as Error).message}
          </p>
        ) : (
          <div className="mt-4 space-y-4">
            <div className="grid gap-4 sm:grid-cols-3">
              <div className="flex flex-col gap-1">
                <label htmlFor="quota-input" className="text-xs font-medium text-slate-700">
                  Originals quota (bytes)
                </label>
                <input
                  id="quota-input"
                  type="number"
                  value={quotaBytesStr}
                  onChange={e => setQuotaBytesStr(e.target.value)}
                  className="rounded-lg border border-slate-300 px-3 py-2 text-sm text-slate-900"
                />
              </div>

              <div className="flex flex-col gap-1">
                <label htmlFor="reserve-input" className="text-xs font-medium text-slate-700">
                  Minimum free reserve (bytes)
                </label>
                <input
                  id="reserve-input"
                  type="number"
                  value={reserveBytesStr}
                  onChange={e => setReserveBytesStr(e.target.value)}
                  className="rounded-lg border border-slate-300 px-3 py-2 text-sm text-slate-900"
                />
              </div>

              <div className="flex flex-col gap-1">
                <label htmlFor="max-file-input" className="text-xs font-medium text-slate-700">
                  Max file bytes (&le; 67,108,864)
                </label>
                <input
                  id="max-file-input"
                  type="number"
                  value={maxFileBytesStr}
                  onChange={e => setMaxFileBytesStr(e.target.value)}
                  className="rounded-lg border border-slate-300 px-3 py-2 text-sm text-slate-900"
                />
              </div>
            </div>

            <label className="flex items-center gap-2 text-sm font-medium text-slate-800">
              <input
                type="checkbox"
                checked={accepting}
                onChange={e => setAccepting(e.target.checked)}
                className="h-4 w-4 rounded border-slate-300"
              />
              Accept incoming device backups
            </label>

            {formError ? (
              <p className="rounded-lg bg-red-50 px-3 py-2 text-sm text-red-800">{formError}</p>
            ) : null}
            {formNotice ? (
              <p className="rounded-lg bg-emerald-50 px-3 py-2 text-sm text-emerald-900">{formNotice}</p>
            ) : null}

            <button
              type="submit"
              disabled={updateMutation.isPending}
              className="rounded-lg bg-slate-900 px-4 py-2 text-sm font-medium text-white disabled:opacity-45"
            >
              Save policy
            </button>
          </div>
        )}
      </form>
    </section>
  );
}

function Metric({ label, value, raw }: { label: string; value: string; raw?: number }) {
  return (
    <div className="rounded-lg border border-slate-200 p-3">
      <dt className="text-xs font-medium text-slate-500">{label}</dt>
      <dd className="mt-1 font-semibold text-slate-900">{value}</dd>
      {raw !== undefined ? <dd className="text-xs text-slate-400">{raw.toLocaleString()} bytes</dd> : null}
    </div>
  );
}
