import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ApiClient } from '../api/client';

type ContactsPageProps = {
  apiClient: ApiClient;
  enabled: boolean;
};

type ActiveTab = 'contacts' | 'calls';

function formatDuration(sec: number): string {
  if (!Number.isFinite(sec) || sec <= 0) return '0s';
  const hrs = Math.floor(sec / 3600);
  const mins = Math.floor((sec % 3600) / 60);
  const rem = sec % 60;
  if (hrs > 0) return `${hrs}h ${mins}m ${rem}s`;
  if (mins > 0) return `${mins}m ${rem}s`;
  return `${rem}s`;
}

function formatShortDate(iso: string): string {
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return iso;
  return new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

export function ContactsPage({ apiClient, enabled }: ContactsPageProps) {
  const [activeTab, setActiveTab] = useState<ActiveTab>('contacts');
  const [deviceId, setDeviceId] = useState('');
  const [callType, setCallType] = useState('');
  const [draftQ, setDraftQ] = useState('');
  const [appliedQ, setAppliedQ] = useState('');
  const [contactsCursorStack, setContactsCursorStack] = useState<(string | null)[]>([null]);
  const [callsCursorStack, setCallsCursorStack] = useState<(string | null)[]>([null]);
  const [selectedContactIds, setSelectedContactIds] = useState<string[]>([]);
  const [deleteBanner, setDeleteBanner] = useState<string | null>(null);
  const queryClient = useQueryClient();

  const PAGE_SIZE = 200;
  const currentContactsCursor = contactsCursorStack[contactsCursorStack.length - 1] ?? null;
  const currentCallsCursor = callsCursorStack[callsCursorStack.length - 1] ?? null;

  const devicesQuery = useQuery({
    queryKey: ['admin', 'devices', 'filter-list'],
    queryFn: ({ signal }) => apiClient.fetchDevices(null, 100, signal),
    enabled,
  });

  const contactsQuery = useQuery({
    queryKey: ['admin', 'contacts', deviceId, appliedQ, currentContactsCursor],
    queryFn: ({ signal }) =>
      apiClient.fetchContacts(
        { deviceId, q: appliedQ, cursor: currentContactsCursor, limit: PAGE_SIZE },
        signal,
      ),
    enabled: enabled && activeTab === 'contacts',
  });

  const callLogsQuery = useQuery({
    queryKey: ['admin', 'call-logs', deviceId, callType, appliedQ, currentCallsCursor],
    queryFn: ({ signal }) =>
      apiClient.fetchCallLogs(
        { deviceId, callType, q: appliedQ, cursor: currentCallsCursor, limit: PAGE_SIZE },
        signal,
      ),
    enabled: enabled && activeTab === 'calls',
  });

  const deleteContactMutation = useMutation({
    mutationFn: (contactId: string) => apiClient.deleteContact(contactId),
    onSuccess: res => {
      setSelectedContactIds(prev => prev.filter(id => !res.deleted_ids.includes(id)));
      setDeleteBanner(`Deleted ${res.deleted_count} contact.`);
      void queryClient.invalidateQueries({ queryKey: ['admin', 'contacts'] });
    },
    onError: err => {
      setDeleteBanner(`Delete failed: ${(err as Error).message}`);
    },
  });

  const batchDeleteContactsMutation = useMutation({
    mutationFn: (contactIds: string[]) => apiClient.deleteContactsBatch(contactIds),
    onSuccess: res => {
      setSelectedContactIds(prev => prev.filter(id => !res.deleted_ids.includes(id)));
      setDeleteBanner(`Deleted ${res.deleted_count} contacts.`);
      void queryClient.invalidateQueries({ queryKey: ['admin', 'contacts'] });
    },
    onError: err => {
      setDeleteBanner(`Batch delete failed: ${(err as Error).message}`);
    },
  });

  const isDeleting = deleteContactMutation.isPending || batchDeleteContactsMutation.isPending;

  if (!enabled) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <h2 className="text-lg font-semibold text-slate-900">Contacts & Calls</h2>
        <p className="mt-2 text-sm text-slate-600">
          Connect to your private tailnet server to view synced contacts and call logs from each phone.
        </p>
      </section>
    );
  }

  return (
    <section className="space-y-4">
      <div className="rounded-xl border border-slate-200 bg-white p-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-lg font-semibold text-slate-900">Contacts & Call Logs</h2>
            <p className="text-xs text-slate-500">
              Synced automatically from each paired Android device.
            </p>
          </div>
          <div className="flex rounded-lg border border-slate-200 bg-slate-100 p-1">
            <button
              type="button"
              onClick={() => setActiveTab('contacts')}
              className={`rounded-md px-3 py-1.5 text-xs font-semibold ${
                activeTab === 'contacts'
                  ? 'bg-white text-slate-900 shadow-sm'
                  : 'text-slate-600 hover:text-slate-900'
              }`}
            >
              Contacts
              {contactsQuery.data?.total_count !== undefined && contactsQuery.data?.total_count !== null
                ? ` (${contactsQuery.data.total_count})`
                : ''}
            </button>
            <button
              type="button"
              onClick={() => setActiveTab('calls')}
              className={`rounded-md px-3 py-1.5 text-xs font-semibold ${
                activeTab === 'calls'
                  ? 'bg-white text-slate-900 shadow-sm'
                  : 'text-slate-600 hover:text-slate-900'
              }`}
            >
              Call Logs
              {callLogsQuery.data?.total_count !== undefined && callLogsQuery.data?.total_count !== null
                ? ` (${callLogsQuery.data.total_count})`
                : ''}
            </button>
          </div>
        </div>

        <form
          className="mt-4 grid gap-3 sm:grid-cols-2 lg:grid-cols-4"
          onSubmit={e => {
            e.preventDefault();
            setContactsCursorStack([null]);
            setCallsCursorStack([null]);
            setAppliedQ(draftQ.trim());
          }}
        >
          <div className="flex flex-col gap-1">
            <label htmlFor="contacts-device-filter" className="text-xs font-medium text-slate-700">
              Phone
            </label>
            <select
              id="contacts-device-filter"
              value={deviceId}
              onChange={e => {
                setContactsCursorStack([null]);
                setCallsCursorStack([null]);
                setDeviceId(e.target.value);
              }}
              className="rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-sm text-slate-900"
            >
              <option value="">All phones</option>
              {(devicesQuery.data?.items ?? []).map(d => (
                <option key={d.id} value={d.id}>
                  {d.display_name} ({d.id.slice(0, 8)})
                </option>
              ))}
            </select>
          </div>

          {activeTab === 'calls' ? (
            <div className="flex flex-col gap-1">
              <label htmlFor="calls-type-filter" className="text-xs font-medium text-slate-700">
                Call type
              </label>
              <select
                id="calls-type-filter"
                value={callType}
                onChange={e => {
                  setCallsCursorStack([null]);
                  setCallType(e.target.value);
                }}
                className="rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-sm text-slate-900"
              >
                <option value="">All types</option>
                <option value="incoming">Incoming</option>
                <option value="outgoing">Outgoing</option>
                <option value="missed">Missed</option>
              </select>
            </div>
          ) : null}

          <div className="flex flex-col gap-1">
            <label htmlFor="contacts-search" className="text-xs font-medium text-slate-700">
              Search
            </label>
            <input
              id="contacts-search"
              type="text"
              value={draftQ}
              onChange={e => setDraftQ(e.target.value)}
              placeholder="Name, phone number, or email"
              className="rounded-lg border border-slate-300 px-2.5 py-2 text-sm text-slate-900"
            />
          </div>

          <div className="flex items-end gap-2">
            <button
              type="submit"
              className="rounded-lg bg-slate-900 px-4 py-2 text-sm font-medium text-white"
            >
              Search
            </button>
            {appliedQ ? (
              <button
                type="button"
                onClick={() => {
                  setDraftQ('');
                  setAppliedQ('');
                  setContactsCursorStack([null]);
                  setCallsCursorStack([null]);
                }}
                className="rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm font-medium text-slate-700"
              >
                Clear
              </button>
            ) : null}
          </div>
        </form>
      </div>

      {activeTab === 'contacts' ? (
        contactsQuery.isPending ? (
          <div className="rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600">
            Loading contacts…
          </div>
        ) : contactsQuery.isError ? (
          <div className="rounded-xl border border-red-200 bg-red-50 p-6 text-sm text-red-800">
            Contacts unavailable: {(contactsQuery.error as Error).message}
          </div>
        ) : contactsQuery.data.items.length === 0 ? (
          <div className="rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600">
            No contacts synced yet.
          </div>
        ) : (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-200 bg-white px-4 py-3">
              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={isDeleting || selectedContactIds.length === 0}
                  onClick={() => {
                    if (
                      window.confirm(
                        `Delete ${selectedContactIds.length} selected contact(s) permanently?`,
                      )
                    ) {
                      batchDeleteContactsMutation.mutate(selectedContactIds);
                    }
                  }}
                  className="rounded-lg border border-red-300 bg-red-50 px-3 py-1.5 text-xs font-semibold text-red-700 disabled:opacity-45"
                >
                  Delete selected ({selectedContactIds.length})
                </button>
                <button
                  type="button"
                  disabled={isDeleting || contactsQuery.data.items.length === 0}
                  onClick={() => {
                    const pageIds = contactsQuery.data.items.map(c => c.id);
                    if (
                      window.confirm(
                        `Delete all ${pageIds.length} contacts on this page permanently?`,
                      )
                    ) {
                      batchDeleteContactsMutation.mutate(pageIds);
                    }
                  }}
                  className="rounded-lg border border-red-300 bg-white px-3 py-1.5 text-xs font-semibold text-red-700 disabled:opacity-45"
                >
                  Delete page ({contactsQuery.data.items.length})
                </button>
                {selectedContactIds.length > 0 ? (
                  <button
                    type="button"
                    onClick={() => setSelectedContactIds([])}
                    className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-600"
                  >
                    Clear selection
                  </button>
                ) : null}
              </div>
              {deleteBanner ? (
                <span className="text-xs font-medium text-slate-700">{deleteBanner}</span>
              ) : null}
            </div>

            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {contactsQuery.data.items.map(contact => {
                const checked = selectedContactIds.includes(contact.id);
                return (
                  <article
                    key={contact.id}
                    className={`rounded-xl border bg-white p-4 ${
                      checked ? 'border-red-300 ring-1 ring-red-200' : 'border-slate-200'
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <label className="flex items-start gap-2">
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() =>
                            setSelectedContactIds(prev =>
                              checked ? prev.filter(id => id !== contact.id) : [...prev, contact.id],
                            )
                          }
                          className="mt-0.5 h-4 w-4 rounded border-slate-300"
                        />
                        <h3 className="text-sm font-semibold text-slate-900">
                          {contact.display_name}
                        </h3>
                      </label>
                      <span className="rounded-full bg-slate-100 px-2 py-0.5 text-[11px] font-medium text-slate-600">
                        {contact.device_name}
                      </span>
                    </div>
                    {contact.phone_numbers.length > 0 ? (
                      <div className="mt-2 space-y-0.5 text-xs text-slate-700">
                        {contact.phone_numbers.map((num, idx) => (
                          <p key={`${contact.id}-p-${idx}`} className="font-mono">
                            {num}
                          </p>
                        ))}
                      </div>
                    ) : (
                      <p className="mt-2 text-xs text-slate-400">No phone number</p>
                    )}
                    {contact.emails.length > 0 ? (
                      <div className="mt-2 space-y-0.5 text-xs text-slate-600">
                        {contact.emails.map((email, idx) => (
                          <p key={`${contact.id}-e-${idx}`} className="truncate" title={email}>
                            {email}
                          </p>
                        ))}
                      </div>
                    ) : null}
                    <div className="mt-3 flex justify-end border-t border-slate-100 pt-2">
                      <button
                        type="button"
                        disabled={isDeleting}
                        onClick={() => {
                          if (window.confirm(`Delete contact "${contact.display_name}"?`)) {
                            deleteContactMutation.mutate(contact.id);
                          }
                        }}
                        className="rounded-md border border-red-200 bg-red-50 px-2.5 py-1 text-xs font-medium text-red-700 hover:bg-red-100 disabled:opacity-45"
                      >
                        Delete
                      </button>
                    </div>
                  </article>
                );
              })}
            </div>
          </>
        )
      ) : callLogsQuery.isPending ? (
        <div className="rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600">
          Loading call logs…
        </div>
      ) : callLogsQuery.isError ? (
        <div className="rounded-xl border border-red-200 bg-red-50 p-6 text-sm text-red-800">
          Call logs unavailable: {(callLogsQuery.error as Error).message}
        </div>
      ) : callLogsQuery.data.items.length === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600">
          No call logs synced yet.
        </div>
      ) : (
        <div className="overflow-hidden rounded-xl border border-slate-200 bg-white">
          <table className="min-w-full divide-y divide-slate-200 text-sm">
            <thead className="bg-slate-50 text-left text-xs font-semibold uppercase tracking-wide text-slate-600">
              <tr>
                <th className="px-4 py-3">Contact / Number</th>
                <th className="px-4 py-3">Type</th>
                <th className="px-4 py-3">Date & Time</th>
                <th className="px-4 py-3">Duration</th>
                <th className="px-4 py-3">Phone</th>
              </tr>
            </thead>
              <tbody className="divide-y divide-slate-100">
                {callLogsQuery.data.items.map(call => (
                  <tr key={call.id} className="hover:bg-slate-50">
                    <td className="px-4 py-3">
                      <p className="font-medium text-slate-900">
                        {call.contact_name ?? call.phone_number}
                      </p>
                      {call.contact_name ? (
                        <p className="font-mono text-xs text-slate-500">{call.phone_number}</p>
                      ) : null}
                    </td>
                    <td className="px-4 py-3">
                      <span
                        className={`rounded-full px-2.5 py-0.5 text-xs font-semibold capitalize ${
                          call.call_type === 'missed'
                            ? 'bg-red-100 text-red-800'
                            : call.call_type === 'incoming'
                            ? 'bg-emerald-100 text-emerald-800'
                            : call.call_type === 'outgoing'
                            ? 'bg-sky-100 text-sky-800'
                            : 'bg-slate-100 text-slate-700'
                        }`}
                      >
                        {call.call_type}
                      </span>
                    </td>
                    <td className="px-4 py-3 text-xs text-slate-700" title={call.called_at}>
                      {formatShortDate(call.called_at)}
                    </td>
                    <td className="px-4 py-3 text-xs font-medium text-slate-700">
                      {formatDuration(call.duration_sec)}
                    </td>
                    <td className="px-4 py-3 text-xs text-slate-600">{call.device_name}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
      )}

      {(() => {
        const isContacts = activeTab === 'contacts';
        const data = isContacts ? contactsQuery.data : callLogsQuery.data;
        const stack = isContacts ? contactsCursorStack : callsCursorStack;
        const setStack = isContacts ? setContactsCursorStack : setCallsCursorStack;
        const total = data?.total_count ?? null;
        const totalPages = total !== null ? Math.max(1, Math.ceil(total / PAGE_SIZE)) : null;
        return (
          <div className="flex items-center justify-between rounded-xl border border-slate-200 bg-white px-4 py-3">
            <button
              type="button"
              disabled={stack.length <= 1}
              onClick={() => setStack(prev => (prev.length > 1 ? prev.slice(0, -1) : prev))}
              className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
            >
              Previous page
            </button>
            <span className="text-xs text-slate-500">
              Page {stack.length}
              {totalPages !== null ? ` of ${totalPages}` : ''} ({PAGE_SIZE}/page)
              {total !== null ? ` · ${total} total` : ''}
            </span>
            <button
              type="button"
              disabled={!data?.next_cursor}
              onClick={() => {
                const next = data?.next_cursor;
                if (!next) return;
                setStack(prev => [...prev, next]);
              }}
              className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
            >
              Next page
            </button>
          </div>
        );
      })()}
    </section>
  );
}
