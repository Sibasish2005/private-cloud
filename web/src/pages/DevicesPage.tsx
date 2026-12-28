import { useEffect, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ApiClient, ApiClientError } from '../api/client';
import type { CreateInvitationResponse, DeviceDto } from '../api/types';
import { formatTimestamp, isWithin24Hours } from '../utils/format';

type DevicesPageProps = {
  apiClient: ApiClient;
  enabled: boolean;
};

const MAX_CURSOR_STACK = 25;

function formatShortTimestamp(iso: string | null | undefined, emptyLabel = 'None'): string {
  if (!iso) {
    return emptyLabel;
  }
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) {
    return iso;
  }
  return new Date(ms).toLocaleString(undefined, {
    dateStyle: 'medium',
    timeStyle: 'short',
  });
}

export function DevicesPage({ apiClient, enabled }: DevicesPageProps) {
  const queryClient = useQueryClient();
  const [cursorStack, setCursorStack] = useState<(string | null)[]>([null]);
  const [peerInput, setPeerInput] = useState('');
  const [issuedInvite, setIssuedInvite] = useState<CreateInvitationResponse | null>(null);
  const [inviteError, setInviteError] = useState<string | null>(null);
  const [revokeTarget, setRevokeTarget] = useState<DeviceDto | null>(null);
  const [removeTarget, setRemoveTarget] = useState<DeviceDto | null>(null);
  const [revokeResultMsg, setRevokeResultMsg] = useState<string | null>(null);

  const currentCursor = cursorStack[cursorStack.length - 1] ?? null;

  useEffect(() => {
    if (!enabled) {
      setIssuedInvite(null);
      setRevokeTarget(null);
      setRemoveTarget(null);
      setCursorStack([null]);
    }
  }, [enabled]);

  const query = useQuery({
    queryKey: ['admin', 'devices', currentCursor],
    queryFn: ({ signal }) => apiClient.fetchDevices(currentCursor, 40, signal),
    enabled,
    refetchInterval: enabled ? 60_000 : false,
    refetchIntervalInBackground: false,
  });

  const inviteMutation = useMutation({
    mutationFn: (peerId: string) => apiClient.createInvitation(peerId),
    onSuccess: res => {
      setInviteError(null);
      setIssuedInvite(res);
      setPeerInput('');
    },
    onError: err => {
      setIssuedInvite(null);
      setInviteError(err instanceof Error ? err.message : 'Unable to issue invitation');
    },
  });

  const revokeMutation = useMutation({
    mutationFn: (deviceId: string) => apiClient.revokeDevice(deviceId),
    onSuccess: updated => {
      setRevokeTarget(null);
      setRevokeResultMsg(
        `Revoked ${updated.display_name} — uploads blocked until you Re-open it.`,
      );
      void queryClient.invalidateQueries({ queryKey: ['admin', 'devices'] });
      void queryClient.invalidateQueries({ queryKey: ['admin', 'overview'] });
    },
  });

  const reopenMutation = useMutation({
    mutationFn: (deviceId: string) => apiClient.reopenDevice(deviceId),
    onSuccess: updated => {
      setRevokeResultMsg(`Access restored for ${updated.display_name}. Pending uploads can resume when the phone next checks in.`);
      void queryClient.invalidateQueries({ queryKey: ['admin', 'devices'] });
      void queryClient.invalidateQueries({ queryKey: ['admin', 'overview'] });
    },
    onError: err => {
      setRevokeResultMsg(err instanceof Error ? err.message : 'Unable to re-open device');
    },
  });

  const commandMutation = useMutation({
    mutationFn: ({
      deviceId,
      command,
    }: {
      deviceId: string;
      command: 'ping' | 'scan_now' | 'upload_now' | 'sync_contacts';
    }) => apiClient.sendDeviceCommand(deviceId, command),
    onSuccess: updated => {
      setRevokeResultMsg(
        `Queued "${updated.pending_command}" for ${updated.display_name}. It will run on the next check-in (within ~15 min).`,
      );
      void queryClient.invalidateQueries({ queryKey: ['admin', 'devices'] });
    },
    onError: err => {
      setRevokeResultMsg(err instanceof Error ? err.message : 'Unable to queue command');
    },
  });

  const removeMutation = useMutation({
    mutationFn: (deviceId: string) => apiClient.removeDevice(deviceId),
    onSuccess: (_res, deviceId) => {
      const name = removeTarget?.display_name ?? deviceId;
      setRemoveTarget(null);
      setRevokeResultMsg(
        `Removed ${name}. Its credentials were erased; the phone must reinstall/re-pair to connect again.`,
      );
      void queryClient.invalidateQueries({ queryKey: ['admin', 'devices'] });
      void queryClient.invalidateQueries({ queryKey: ['admin', 'overview'] });
    },
  });

  if (!enabled) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <h2 className="text-lg font-semibold text-slate-900">Devices</h2>
        <p className="mt-2 text-sm text-slate-600">
          Connect to your private tailnet server to manage paired Android devices and invitations.
        </p>
      </section>
    );
  }

  return (
    <section className="space-y-6">
      <div className="rounded-xl border border-slate-200 bg-white p-5">
        <h2 className="text-base font-semibold text-slate-900">Issue one-time phone invitation</h2>
        <p className="mt-1 text-xs text-slate-600">
          Enter <code className="rounded bg-slate-100 px-1">*</code> to allow any phone with this code (when public device access is enabled), or enter a specific Tailscale peer ID. Codes expire after 10 minutes.
        </p>
        <form
          className="mt-3 flex flex-wrap items-end gap-3"
          onSubmit={e => {
            e.preventDefault();
            if (!peerInput.trim()) return;
            inviteMutation.mutate(peerInput.trim());
          }}
        >
          <div className="flex flex-col gap-1">
            <label htmlFor="peer-id-input" className="text-xs font-medium text-slate-700">
              Tailnet peer ID
            </label>
            <input
              id="peer-id-input"
              type="text"
              value={peerInput}
              onChange={e => setPeerInput(e.target.value)}
              placeholder="* (any phone) or node-pixel-9"
              className="w-64 rounded-lg border border-slate-300 px-3 py-2 text-sm text-slate-900"
            />
          </div>
          <button
            type="submit"
            disabled={inviteMutation.isPending || !peerInput.trim()}
            className="rounded-lg bg-slate-900 px-4 py-2 text-sm font-medium text-white disabled:opacity-45"
          >
            Issue invitation
          </button>
        </form>

        {inviteError ? (
          <p className="mt-3 rounded-lg bg-red-50 px-3 py-2 text-sm text-red-800">{inviteError}</p>
        ) : null}

        {issuedInvite ? (
          <div className="mt-3 rounded-lg border border-amber-300 bg-amber-50 p-3 text-sm text-amber-950">
            <p className="font-semibold">
              Single-use invitation for peer <span>{issuedInvite.peer_id}</span>
            </p>
            <p className="mt-1 break-all font-mono text-sm font-bold">{issuedInvite.invite}</p>
            <p className="mt-1 text-xs">
              Expires at {formatTimestamp(issuedInvite.expires_at)}. Keep this private; it disappears on disconnect or refresh.
            </p>
          </div>
        ) : null}
      </div>

      {revokeResultMsg ? (
        <div className="rounded-lg border border-slate-300 bg-white px-4 py-3 text-sm text-slate-800">
          {revokeResultMsg}
        </div>
      ) : null}

      {revokeTarget ? (
        <div
          role="dialog"
          aria-modal="true"
          className="rounded-xl border-2 border-amber-300 bg-amber-50 p-5"
        >
          <h3 className="text-base font-semibold text-amber-950">Confirm revoke (suspend)</h3>
          <p className="mt-1 text-sm text-amber-900">
            Suspend access for device <span className="font-semibold">{revokeTarget.display_name}</span> (
            <span className="font-mono text-xs">{revokeTarget.id}</span>)? It will be blocked from sending any data
            until you click <span className="font-semibold">Re-open</span>.
          </p>
          {revokeMutation.isError ? (
            <p className="mt-2 text-sm text-red-800">
              {(revokeMutation.error as ApiClientError | Error).message}
            </p>
          ) : null}
          <div className="mt-4 flex gap-3">
            <button
              type="button"
              disabled={revokeMutation.isPending}
              onClick={() => revokeMutation.mutate(revokeTarget.id)}
              className="rounded-lg bg-amber-700 px-4 py-2 text-sm font-medium text-white hover:bg-amber-800 disabled:opacity-50"
            >
              Confirm revoke
            </button>
            <button
              type="button"
              disabled={revokeMutation.isPending}
              onClick={() => setRevokeTarget(null)}
              className="rounded-lg border border-slate-300 bg-white px-4 py-2 text-sm font-medium text-slate-700"
            >
              Cancel
            </button>
          </div>
        </div>
      ) : null}

      {removeTarget ? (
        <div
          role="dialog"
          aria-modal="true"
          className="rounded-xl border-2 border-red-300 bg-red-50 p-5"
        >
          <h3 className="text-base font-semibold text-red-950">Confirm permanent removal</h3>
          <p className="mt-1 text-sm text-red-900">
            Permanently remove device <span className="font-semibold">{removeTarget.display_name}</span> (
            <span className="font-mono text-xs">{removeTarget.id}</span>)? Its credentials will be erased so the
            user must reinstall or re-pair the app to connect again. Existing backed-up photos stay safe on the server.
          </p>
          {removeMutation.isError ? (
            <p className="mt-2 text-sm text-red-800">
              {(removeMutation.error as ApiClientError | Error).message}
            </p>
          ) : null}
          <div className="mt-4 flex gap-3">
            <button
              type="button"
              disabled={removeMutation.isPending}
              onClick={() => removeMutation.mutate(removeTarget.id)}
              className="rounded-lg bg-red-700 px-4 py-2 text-sm font-medium text-white hover:bg-red-800 disabled:opacity-50"
            >
              Confirm remove
            </button>
            <button
              type="button"
              disabled={removeMutation.isPending}
              onClick={() => setRemoveTarget(null)}
              className="rounded-lg border border-slate-300 bg-white px-4 py-2 text-sm font-medium text-slate-700"
            >
              Cancel
            </button>
          </div>
        </div>
      ) : null}

      <div className="rounded-xl border border-slate-200 bg-white p-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-lg font-semibold text-slate-900">Enrolled devices</h2>
          <button
            type="button"
            onClick={() => void query.refetch()}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700"
          >
            Refresh
          </button>
        </div>

        {query.isPending ? (
          <p className="mt-4 text-sm text-slate-600">Loading device inventory…</p>
        ) : query.isError ? (
          <p className="mt-4 rounded-lg bg-red-50 px-3 py-2 text-sm text-red-800">
            Devices unavailable: {(query.error as Error).message}
          </p>
        ) : query.data.items.length === 0 ? (
          <p className="mt-4 text-sm text-slate-600">No devices enrolled yet.</p>
        ) : (
          <div className="mt-4 space-y-3">
            {query.data.items.map(device => {
              const recent = isWithin24Hours(device.last_seen_at);
              const blockedCount = device.reported_blocked ?? 0;
              return (
                <article
                  key={device.id}
                  className="rounded-xl border border-slate-200 bg-slate-50/40 p-4"
                >
                  <div className="flex flex-wrap items-start justify-between gap-3">
                    <div>
                      <h3 className="text-base font-semibold text-slate-900">{device.display_name}</h3>
                      <p className="mt-0.5 text-xs text-slate-500" title={device.id}>
                        Android {device.android_version} · App {device.app_version} ·{' '}
                        <span className="font-mono">{device.id.slice(0, 8)}</span>
                      </p>
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className={`rounded-full px-2.5 py-0.5 text-xs font-semibold ${
                          device.auth_status === 'active'
                            ? 'bg-emerald-100 text-emerald-800'
                            : 'bg-slate-200 text-slate-700'
                        }`}
                      >
                        {device.auth_status}
                      </span>
                      <span
                        className={`rounded-full px-2.5 py-0.5 text-xs font-medium ${
                          recent ? 'bg-sky-100 text-sky-900' : 'bg-slate-100 text-slate-700'
                        }`}
                      >
                        {recent ? 'Recent (within 24h)' : 'Over 24h ago'}
                      </span>
                      {device.auth_status === 'active' ? (
                        <button
                          type="button"
                          onClick={() => {
                            setRemoveTarget(null);
                            setRevokeTarget(device);
                          }}
                          className="rounded-lg border border-amber-300 bg-white px-3 py-1 text-xs font-semibold text-amber-800 hover:bg-amber-50"
                        >
                          Revoke
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={reopenMutation.isPending}
                          onClick={() => reopenMutation.mutate(device.id)}
                          className="rounded-lg border border-emerald-300 bg-white px-3 py-1 text-xs font-semibold text-emerald-700 hover:bg-emerald-50 disabled:opacity-50"
                        >
                          Re-open
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          setRevokeTarget(null);
                          setRemoveTarget(device);
                        }}
                        className="rounded-lg border border-red-300 bg-white px-3 py-1 text-xs font-semibold text-red-700 hover:bg-red-50"
                      >
                        Remove
                      </button>
                    </div>
                  </div>

                  <div className="mt-4 grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
                    <div className="rounded-lg border border-slate-200 bg-white p-3">
                      <p className="text-xs font-medium text-slate-500">Photos uploaded</p>
                      <p className="mt-1 text-xl font-bold text-slate-900">
                        {device.completed_count.toLocaleString()}
                      </p>
                    </div>

                    <div className="rounded-lg border border-slate-200 bg-white p-3">
                      <p className="text-xs font-medium text-slate-500">Pending</p>
                      <p className="mt-1 text-xl font-bold text-slate-900">
                        {device.reported_pending !== null ? device.reported_pending.toLocaleString() : '—'}
                      </p>
                      <p className="mt-0.5 text-xs text-slate-500">
                        {device.reported_state ? `Backup ${device.reported_state}` : 'No device report yet'}
                        {blockedCount > 0 ? ` · ${blockedCount.toLocaleString()} blocked` : ''}
                      </p>
                    </div>

                    <div className="rounded-lg border border-slate-200 bg-white p-3">
                      <p className="text-xs font-medium text-slate-500">Last backup</p>
                      <p
                        className="mt-1 text-sm font-semibold text-slate-900"
                        title={device.last_success_at ?? undefined}
                      >
                        {formatShortTimestamp(device.last_success_at, 'No backups yet')}
                      </p>
                    </div>

                    <div className="rounded-lg border border-slate-200 bg-white p-3">
                      <p className="text-xs font-medium text-slate-500">Last contact</p>
                      <p
                        className="mt-1 text-sm font-semibold text-slate-900"
                        title={device.last_seen_at}
                      >
                        {formatShortTimestamp(device.last_seen_at)}
                      </p>
                      <p className="mt-0.5 text-xs text-slate-500" title={device.enrolled_at}>
                        Enrolled {formatShortTimestamp(device.enrolled_at)}
                      </p>
                    </div>
                  </div>

                  {device.reported_error ||
                  device.last_error_detail ||
                  device.revoked_at ||
                  device.battery_pct !== undefined ||
                  device.network_type ||
                  device.battery_opt_ignored !== undefined ? (
                    <div className="mt-3 flex flex-wrap gap-2 text-xs">
                      {(() => {
                        const ageMs = Date.now() - new Date(device.last_seen_at).getTime();
                        const ageMin = Math.max(0, Math.round(ageMs / 60000));
                        if (ageMs <= 25 * 60 * 1000) {
                          return (
                            <span className="rounded bg-emerald-100 px-2 py-1 font-medium text-emerald-800">
                              Live check-in ({ageMin}m ago)
                            </span>
                          );
                        }
                        if (ageMs <= 2 * 60 * 60 * 1000) {
                          return (
                            <span className="rounded bg-amber-100 px-2 py-1 font-medium text-amber-900">
                              Delayed ({ageMin}m ago)
                            </span>
                          );
                        }
                        const ageHrs = Math.round(ageMs / 3600000);
                        return (
                          <span className="rounded bg-red-100 px-2 py-1 font-medium text-red-800">
                            No check-in for {ageHrs}h — offline, Doze/OEM kill, or Force Stopped
                          </span>
                        );
                      })()}
                      {device.battery_pct !== null && device.battery_pct !== undefined ? (
                        <span className="rounded bg-slate-200 px-2 py-1 text-slate-800">
                          Battery {device.battery_pct}%{device.is_charging ? ' (charging)' : ''}
                        </span>
                      ) : null}
                      {device.network_type ? (
                        <span className="rounded bg-slate-200 px-2 py-1 text-slate-800">
                          Net: {device.network_type}
                        </span>
                      ) : null}
                      {device.battery_opt_ignored === false ? (
                        <span className="rounded bg-amber-100 px-2 py-1 text-amber-900">
                          Battery optimization ON (may sleep)
                        </span>
                      ) : device.battery_opt_ignored === true ? (
                        <span className="rounded bg-emerald-50 px-2 py-1 text-emerald-800">
                          Background unrestricted
                        </span>
                      ) : null}
                      {device.reported_error ? (
                        <span className="rounded bg-amber-100 px-2 py-1 text-amber-900">
                          Error: {device.reported_error}
                        </span>
                      ) : null}
                      {device.last_error_detail ? (
                        <span className="rounded bg-amber-100 px-2 py-1 text-amber-900">
                          Detail: {device.last_error_detail}
                        </span>
                      ) : null}
                      {device.revoked_at ? (
                        <span className="rounded bg-slate-200 px-2 py-1 text-slate-700" title={device.revoked_at}>
                          Revoked {formatShortTimestamp(device.revoked_at)}
                        </span>
                      ) : null}
                    </div>
                  ) : null}

                  {device.auth_status === 'active' ? (
                    <div className="mt-3 flex flex-wrap items-center gap-2 border-t border-slate-200 pt-3 text-xs">
                      <span className="font-medium text-slate-600">Server → Phone:</span>
                      <button
                        type="button"
                        disabled={commandMutation.isPending}
                        onClick={() => commandMutation.mutate({ deviceId: device.id, command: 'ping' })}
                        className="rounded border border-slate-300 bg-white px-2.5 py-1 font-medium text-slate-700 hover:bg-slate-100 disabled:opacity-50"
                      >
                        Ping
                      </button>
                      <button
                        type="button"
                        disabled={commandMutation.isPending}
                        onClick={() => commandMutation.mutate({ deviceId: device.id, command: 'scan_now' })}
                        className="rounded border border-slate-300 bg-white px-2.5 py-1 font-medium text-slate-700 hover:bg-slate-100 disabled:opacity-50"
                      >
                        Force scan
                      </button>
                      <button
                        type="button"
                        disabled={commandMutation.isPending}
                        onClick={() => commandMutation.mutate({ deviceId: device.id, command: 'upload_now' })}
                        className="rounded border border-slate-300 bg-white px-2.5 py-1 font-medium text-slate-700 hover:bg-slate-100 disabled:opacity-50"
                      >
                        Force upload
                      </button>
                      {device.pending_command ? (
                        <span className="rounded bg-sky-100 px-2 py-1 text-sky-900">
                          Queued: {device.pending_command}
                        </span>
                      ) : null}
                      {device.last_command_ack ? (
                        <span className="text-slate-500">
                          Last ack: {device.last_command_ack} ({formatShortTimestamp(device.last_command_ack_at ?? null)})
                        </span>
                      ) : null}
                    </div>
                  ) : null}
                </article>
              );
            })}
          </div>
        )}

        <div className="mt-4 flex items-center justify-between">
          <button
            type="button"
            disabled={cursorStack.length <= 1}
            onClick={() => setCursorStack(prev => (prev.length > 1 ? prev.slice(0, -1) : prev))}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
          >
            Previous page
          </button>
          <span className="text-xs text-slate-500">Page {cursorStack.length}</span>
          <button
            type="button"
            disabled={!query.data?.next_cursor}
            onClick={() => {
              const next = query.data?.next_cursor;
              if (!next) return;
              setCursorStack(prev => [...prev.slice(-(MAX_CURSOR_STACK - 1)), next]);
            }}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
          >
            Next page
          </button>
        </div>
      </div>
    </section>
  );
}
