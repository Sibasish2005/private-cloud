import { useEffect, useMemo, useRef, useState } from 'react';
import { Link } from 'react-router-dom';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ApiClient, ApiClientError } from '../api/client';
import type { GalleryFilters, GalleryItemDto } from '../api/types';
import { PreviewQueue } from '../hooks/usePreviewQueue';
import { downloadGalleryZipFromApi, downloadOriginalFromApi } from '../utils/download';
import { formatBytes, formatTimestamp, normalizeFolderFilter } from '../utils/format';

type GalleryPageProps = {
  apiClient: ApiClient;
  enabled: boolean;
};

const EMPTY_FILTERS: GalleryFilters = {
  deviceId: '',
  fromUtc: '',
  toUtc: '',
  folder: '',
  q: '',
};

const MAX_CURSOR_STACK = 25;
const PAGE_SIZE = 40;

export function GalleryPage({ apiClient, enabled }: GalleryPageProps) {
  const queryClient = useQueryClient();
  const previewQueue = useMemo(() => new PreviewQueue(2), []);

  const [draftDeviceId, setDraftDeviceId] = useState('');
  const [draftFromLocal, setDraftFromLocal] = useState('');
  const [draftToLocal, setDraftToLocal] = useState('');
  const [draftFolder, setDraftFolder] = useState('');
  const [draftQ, setDraftQ] = useState('');

  const [appliedFilters, setAppliedFilters] = useState<GalleryFilters>(EMPTY_FILTERS);
  const [filterError, setFilterError] = useState<string | null>(null);
  const [cursorStack, setCursorStack] = useState<(string | null)[]>([null]);

  const [downloadingImageId, setDownloadingImageId] = useState<string | null>(null);
  const [downloadingZip, setDownloadingZip] = useState(false);
  const downloadLockRef = useRef(false);
  const [downloadError, setDownloadError] = useState<string | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [integrityBlockedIds, setIntegrityBlockedIds] = useState<Record<string, boolean>>({});
  const downloadAbortRef = useRef<AbortController | null>(null);

  const currentCursor = cursorStack[cursorStack.length - 1] ?? null;

  useEffect(() => {
    if (!enabled) {
      downloadAbortRef.current?.abort();
      setCursorStack([null]);
      setAppliedFilters(EMPTY_FILTERS);
      setIntegrityBlockedIds({});
    }
  }, [enabled]);

  useEffect(() => {
    return () => {
      downloadAbortRef.current?.abort();
    };
  }, []);

  const devicesQuery = useQuery({
    queryKey: ['admin', 'devices', 'filter-list'],
    queryFn: ({ signal }) => apiClient.fetchDevices(null, 100, signal),
    enabled,
  });

  const galleryQuery = useQuery({
    queryKey: ['admin', 'gallery', appliedFilters, currentCursor],
    queryFn: ({ signal }) => apiClient.fetchGallery(appliedFilters, currentCursor, 40, signal),
    enabled,
  });

  const handleApplyFilters = (e: React.FormEvent) => {
    e.preventDefault();
    setFilterError(null);

    const normalizedFolder = normalizeFolderFilter(draftFolder);
    if (normalizedFolder === null) {
      setFilterError('Folder filter must be a relative path without "..", backslashes, or control characters.');
      return;
    }

    let fromUtc = '';
    let toUtc = '';
    if (draftFromLocal) {
      const ms = Date.parse(draftFromLocal);
      if (!Number.isFinite(ms)) {
        setFilterError('Invalid "From" date/time.');
        return;
      }
      fromUtc = new Date(ms).toISOString();
    }
    if (draftToLocal) {
      const ms = Date.parse(draftToLocal);
      if (!Number.isFinite(ms)) {
        setFilterError('Invalid "To" date/time.');
        return;
      }
      toUtc = new Date(ms).toISOString();
    }
    if (fromUtc && toUtc && Date.parse(fromUtc) >= Date.parse(toUtc)) {
      setFilterError('"From" timestamp must be strictly before "To" timestamp.');
      return;
    }

    if (draftQ.length > 128) {
      setFilterError('Filename search query must be 128 characters or fewer.');
      return;
    }

    setCursorStack([null]);
    setAppliedFilters({
      deviceId: draftDeviceId,
      fromUtc,
      toUtc,
      folder: normalizedFolder,
      q: draftQ.trim(),
    });
  };

  const handleResetFilters = () => {
    setFilterError(null);
    setDraftDeviceId('');
    setDraftFromLocal('');
    setDraftToLocal('');
    setDraftFolder('');
    setDraftQ('');
    setCursorStack([null]);
    setAppliedFilters(EMPTY_FILTERS);
  };

  const handleRefreshFirstPage = () => {
    setCursorStack([null]);
    void galleryQuery.refetch();
  };

  const handleDownloadAllZip = async () => {
    if (downloadLockRef.current) {
      return;
    }
    downloadLockRef.current = true;
    setDownloadError(null);
    setDownloadingZip(true);
    const controller = new AbortController();
    downloadAbortRef.current = controller;

    try {
      await downloadGalleryZipFromApi(
        apiClient,
        {
          deviceId: appliedFilters.deviceId || undefined,
          from: appliedFilters.fromUtc || undefined,
          to: appliedFilters.toUtc || undefined,
          folder: appliedFilters.folder || undefined,
          q: appliedFilters.q || undefined,
        },
        controller.signal,
      );
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') {
        return;
      }
      setDownloadError(err instanceof Error ? err.message : 'ZIP download failed.');
    } finally {
      downloadLockRef.current = false;
      setDownloadingZip(false);
      if (downloadAbortRef.current === controller) {
        downloadAbortRef.current = null;
      }
    }
  };

  const handleDownloadOriginal = async (item: GalleryItemDto) => {
    if (downloadLockRef.current || integrityBlockedIds[item.image_id]) {
      return;
    }
    downloadLockRef.current = true;
    setDownloadError(null);
    setDownloadingImageId(item.image_id);
    const controller = new AbortController();
    downloadAbortRef.current = controller;

    try {
      await downloadOriginalFromApi(apiClient, item.image_id, item.mime_type, controller.signal);
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') {
        return;
      }
      if (err instanceof ApiClientError && err.kind === 'integrity_hold') {
        setIntegrityBlockedIds(prev => ({ ...prev, [item.image_id]: true }));
        setDownloadError(`Original ${item.filename} failed integrity verification and is blocked on server.`);
      } else {
        setDownloadError(err instanceof Error ? err.message : 'Original download failed.');
      }
    } finally {
      downloadLockRef.current = false;
      setDownloadingImageId(null);
      if (downloadAbortRef.current === controller) {
        downloadAbortRef.current = null;
      }
    }
  };

  const invalidateAfterDelete = async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['admin', 'gallery'] }),
      queryClient.invalidateQueries({ queryKey: ['admin', 'overview'] }),
      queryClient.invalidateQueries({ queryKey: ['admin', 'storage'] }),
    ]);
  };

  const deleteSingleMutation = useMutation({
    mutationFn: (imageId: string) => apiClient.deleteImage(imageId),
    onMutate: () => setDeleteError(null),
    onSuccess: async () => {
      await invalidateAfterDelete();
    },
    onError: err => {
      setDeleteError(err instanceof Error ? err.message : 'Failed to delete image.');
    },
  });

  const deletePageMutation = useMutation({
    mutationFn: (imageIds: string[]) => apiClient.deleteImagesBatch(imageIds),
    onMutate: () => setDeleteError(null),
    onSuccess: async () => {
      setCursorStack(prev => (prev.length > 1 ? prev.slice(0, -1) : prev));
      await invalidateAfterDelete();
    },
    onError: err => {
      setDeleteError(err instanceof Error ? err.message : 'Failed to delete images on this page.');
    },
  });

  const isDeleting = deleteSingleMutation.isPending || deletePageMutation.isPending;

  const handleDeleteOne = (item: GalleryItemDto) => {
    if (isDeleting) return;
    const confirmed = window.confirm(
      `Permanently delete "${item.filename}" from the server? This cannot be undone.`,
    );
    if (!confirmed) return;
    deleteSingleMutation.mutate(item.image_id);
  };

  const handleDeletePage = () => {
    const items = galleryQuery.data?.items ?? [];
    if (isDeleting || items.length === 0) return;
    const confirmed = window.confirm(
      `Permanently delete all ${items.length} image(s) on this page from the server? This cannot be undone.`,
    );
    if (!confirmed) return;
    deletePageMutation.mutate(items.map(item => item.image_id));
  };

  const totalImages = galleryQuery.data?.total_count ?? null;
  const totalPages = totalImages !== null ? Math.max(1, Math.ceil(totalImages / PAGE_SIZE)) : null;

  if (!enabled) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <h2 className="text-lg font-semibold text-slate-900">Gallery</h2>
        <p className="mt-2 text-sm text-slate-600">
          Connect to your private tailnet server to filter and download original backed-up photos.
        </p>
      </section>
    );
  }

  return (
    <section className="space-y-4">
      <form
        onSubmit={handleApplyFilters}
        className="rounded-xl border border-slate-200 bg-white p-5"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-3">
            <h2 className="text-lg font-semibold text-slate-900">Gallery</h2>
            {totalImages !== null && totalPages !== null ? (
              <span className="rounded-full bg-slate-100 px-3 py-1 text-xs font-medium text-slate-700">
                {totalImages} {totalImages === 1 ? 'image' : 'images'} • {totalPages}{' '}
                {totalPages === 1 ? 'page' : 'pages'}
              </span>
            ) : null}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {(totalImages ?? galleryQuery.data?.items.length ?? 0) > 0 ? (
              <button
                type="button"
                disabled={downloadingZip || downloadingImageId !== null || isDeleting}
                onClick={() => void handleDownloadAllZip()}
                className="rounded-lg border border-slate-300 bg-slate-900 px-3 py-1.5 text-sm font-medium text-white hover:bg-slate-800 disabled:opacity-45"
              >
                {downloadingZip ? 'Preparing ZIP…' : 'Download all ZIP'}
              </button>
            ) : null}
            {(galleryQuery.data?.items.length ?? 0) > 0 ? (
              <button
                type="button"
                disabled={isDeleting}
                onClick={handleDeletePage}
                className="rounded-lg border border-red-300 bg-red-50 px-3 py-1.5 text-sm font-medium text-red-700 hover:bg-red-100 disabled:opacity-45"
              >
                {deletePageMutation.isPending
                  ? 'Deleting page…'
                  : `Delete all on this page (${galleryQuery.data?.items.length ?? 0})`}
              </button>
            ) : null}
            <button
              type="button"
              onClick={handleRefreshFirstPage}
              className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700"
            >
              Refresh page 1
            </button>
          </div>
        </div>

        <div className="mt-4 grid gap-3 sm:grid-cols-2 lg:grid-cols-5">
          <div className="flex flex-col gap-1">
            <label htmlFor="filter-device" className="text-xs font-medium text-slate-700">
              Device
            </label>
            <select
              id="filter-device"
              value={draftDeviceId}
              onChange={e => setDraftDeviceId(e.target.value)}
              className="rounded-lg border border-slate-300 bg-white px-2.5 py-2 text-sm text-slate-900"
            >
              <option value="">All devices</option>
              {(devicesQuery.data?.items ?? []).map(d => (
                <option key={d.id} value={d.id}>
                  {d.display_name}
                </option>
              ))}
            </select>
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="filter-from" className="text-xs font-medium text-slate-700">
              From (local)
            </label>
            <input
              id="filter-from"
              type="datetime-local"
              value={draftFromLocal}
              onChange={e => setDraftFromLocal(e.target.value)}
              className="rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm text-slate-900"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="filter-to" className="text-xs font-medium text-slate-700">
              To (local)
            </label>
            <input
              id="filter-to"
              type="datetime-local"
              value={draftToLocal}
              onChange={e => setDraftToLocal(e.target.value)}
              className="rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm text-slate-900"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="filter-folder" className="text-xs font-medium text-slate-700">
              Exact folder
            </label>
            <input
              id="filter-folder"
              type="text"
              value={draftFolder}
              onChange={e => setDraftFolder(e.target.value)}
              placeholder="DCIM/Camera"
              className="rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm text-slate-900"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="filter-q" className="text-xs font-medium text-slate-700">
              Filename contains
            </label>
            <input
              id="filter-q"
              type="text"
              value={draftQ}
              onChange={e => setDraftQ(e.target.value)}
              placeholder="IMG_"
              className="rounded-lg border border-slate-300 px-2.5 py-1.5 text-sm text-slate-900"
            />
          </div>
        </div>

        {filterError ? (
          <p className="mt-3 rounded-lg bg-red-50 px-3 py-2 text-sm text-red-800">{filterError}</p>
        ) : null}

        <div className="mt-4 flex flex-wrap gap-2">
          <button
            type="submit"
            className="rounded-lg bg-slate-900 px-4 py-2 text-sm font-medium text-white"
          >
            Apply filters
          </button>
          <button
            type="button"
            onClick={handleResetFilters}
            className="rounded-lg border border-slate-300 bg-white px-4 py-2 text-sm font-medium text-slate-700"
          >
            Clear filters
          </button>
        </div>
      </form>

      {downloadError ? (
        <div className="rounded-lg border border-red-200 bg-red-50 px-4 py-3 text-sm text-red-800">
          {downloadError}
        </div>
      ) : null}

      {deleteError ? (
        <div className="rounded-lg border border-red-200 bg-red-50 px-4 py-3 text-sm text-red-800">
          {deleteError}
        </div>
      ) : null}

      {galleryQuery.isPending ? (
        <div className="rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600">
          Loading gallery page…
        </div>
      ) : galleryQuery.isError ? (
        <div className="rounded-xl border border-red-200 bg-red-50 p-6 text-sm text-red-800">
          Gallery unavailable: {(galleryQuery.error as Error).message}
        </div>
      ) : galleryQuery.data.items.length === 0 ? (
        <div className="rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600">
          No images match these filters.
        </div>
      ) : (
        <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
          {galleryQuery.data.items.map(item => {
            const isIntegrityBlocked = Boolean(integrityBlockedIds[item.image_id]);
            return (
              <article
                key={item.receipt_id}
                className="flex flex-col justify-between rounded-xl border border-slate-200 bg-white p-4"
              >
                <div>
                  <PreviewTile
                    apiClient={apiClient}
                    previewQueue={previewQueue}
                    imageId={item.image_id}
                    filename={item.filename}
                    enabled={enabled && !isIntegrityBlocked}
                    onIntegrityHold={() =>
                      setIntegrityBlockedIds(prev => ({ ...prev, [item.image_id]: true }))
                    }
                  />
                  <h3 className="mt-3 truncate text-sm font-semibold text-slate-900" title={item.filename}>
                    {item.filename}
                  </h3>
                  <p className="mt-0.5 truncate text-xs text-slate-500">
                    {item.folder ?? 'Root folder'}
                  </p>
                  <p className="mt-1 text-xs text-slate-600">
                    {item.captured_at
                      ? `Captured ${formatTimestamp(item.captured_at)}`
                      : `Backed up ${formatTimestamp(item.backed_up_at)}`}
                  </p>
                  <p className="mt-0.5 text-xs text-slate-500">
                    {item.width}×{item.height} · {formatBytes(item.size_bytes)} · {item.mime_type}
                  </p>
                </div>

                <div className="mt-3 flex gap-2 pt-2">
                  <Link
                    to={`/gallery/${encodeURIComponent(item.image_id)}`}
                    state={{ item }}
                    className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs font-semibold text-slate-800 hover:bg-slate-50"
                  >
                    Zoom
                  </Link>
                  {isIntegrityBlocked ? (
                    <span className="inline-block rounded bg-red-100 px-2 py-1 text-xs font-medium text-red-800">
                      Original unavailable (integrity hold)
                    </span>
                  ) : (
                    <button
                      type="button"
                      disabled={downloadingImageId !== null}
                      onClick={() => void handleDownloadOriginal(item)}
                      className="flex-1 rounded-lg border border-slate-300 bg-slate-50 px-3 py-1.5 text-xs font-semibold text-slate-800 hover:bg-slate-100 disabled:opacity-45"
                    >
                      {downloadingImageId === item.image_id ? 'Downloading…' : 'Download original'}
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={isDeleting}
                    onClick={() => handleDeleteOne(item)}
                    className="rounded-lg border border-red-300 bg-red-50 px-3 py-1.5 text-xs font-semibold text-red-700 hover:bg-red-100 disabled:opacity-45"
                  >
                    Delete
                  </button>
                </div>
              </article>
            );
          })}
        </div>
      )}

      <div className="flex items-center justify-between rounded-xl border border-slate-200 bg-white px-4 py-3">
        <button
          type="button"
          disabled={cursorStack.length <= 1}
          onClick={() => setCursorStack(prev => (prev.length > 1 ? prev.slice(0, -1) : prev))}
          className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
        >
          Previous page
        </button>
        <span className="text-xs text-slate-500">
          Page {cursorStack.length}
          {totalPages !== null ? ` of ${totalPages}` : ''} ({PAGE_SIZE}/page)
          {totalImages !== null ? ` · ${totalImages} total` : ''}
        </span>
        <button
          type="button"
          disabled={!galleryQuery.data?.next_cursor}
          onClick={() => {
            const next = galleryQuery.data?.next_cursor;
            if (!next) return;
            setCursorStack(prev => [...prev.slice(-(MAX_CURSOR_STACK - 1)), next]);
          }}
          className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
        >
          Next page
        </button>
      </div>
    </section>
  );
}

function PreviewTile({
  apiClient,
  previewQueue,
  imageId,
  filename,
  enabled,
  onIntegrityHold,
}: {
  apiClient: ApiClient;
  previewQueue: PreviewQueue;
  imageId: string;
  filename: string;
  enabled: boolean;
  onIntegrityHold: () => void;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const blobUrlRef = useRef<string | null>(null);
  const [visible, setVisible] = useState(typeof IntersectionObserver === 'undefined');
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  const [statusLabel, setStatusLabel] = useState<string>('Waiting for visibility');

  useEffect(() => {
    if (typeof IntersectionObserver === 'undefined') {
      setVisible(true);
      return;
    }
    const el = containerRef.current;
    if (!el) return;
    const observer = new IntersectionObserver(
      entries => {
        if (entries.some(e => e.isIntersecting)) {
          setVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: '80px' },
    );
    observer.observe(el);
    return () => observer.disconnect();
  }, [imageId]);

  useEffect(() => {
    if (!visible || !enabled) {
      return;
    }
    const controller = new AbortController();
    let cancelled = false;

    const loadPreview = async () => {
      setStatusLabel('Loading preview…');
      for (let attempt = 0; attempt < 3; attempt += 1) {
        if (controller.signal.aborted || cancelled) return;
        try {
          const result = await previewQueue.enqueue(controller.signal, () =>
            apiClient.fetchImagePreview(imageId, controller.signal),
          );
          if (cancelled || controller.signal.aborted) return;

          if (result.kind === 'ready') {
            if (blobUrlRef.current) {
              URL.revokeObjectURL(blobUrlRef.current);
            }
            const nextUrl = URL.createObjectURL(result.blob);
            blobUrlRef.current = nextUrl;
            setBlobUrl(nextUrl);
            setStatusLabel('');
            return;
          }

          setStatusLabel('Preview pending…');
          const waitMs = Math.min(result.retryAfterSeconds * 1000, 3_000);
          await new Promise<void>((resolve, reject) => {
            const t = window.setTimeout(resolve, waitMs);
            controller.signal.addEventListener(
              'abort',
              () => {
                window.clearTimeout(t);
                reject(new DOMException('Aborted', 'AbortError'));
              },
              { once: true },
            );
          });
        } catch (err) {
          if (err instanceof DOMException && err.name === 'AbortError') return;
          if (err instanceof ApiClientError && err.kind === 'integrity_hold') {
            setStatusLabel('Integrity hold — unavailable');
            onIntegrityHold();
            return;
          }
          setStatusLabel('Preview unavailable');
          return;
        }
      }
      setStatusLabel('Preview pending on server');
    };

    void loadPreview();

    return () => {
      cancelled = true;
      controller.abort();
      if (blobUrlRef.current) {
        URL.revokeObjectURL(blobUrlRef.current);
        blobUrlRef.current = null;
      }
      setBlobUrl(null);
    };
  }, [visible, enabled, imageId, apiClient, previewQueue, onIntegrityHold]);

  return (
    <div
      ref={containerRef}
      className="flex h-40 w-full items-center justify-center overflow-hidden rounded-lg bg-slate-100"
    >
      {blobUrl ? (
        <img src={blobUrl} alt={filename} className="h-full w-full object-cover" />
      ) : (
        <span className="px-2 text-center text-xs text-slate-500">{statusLabel}</span>
      )}
    </div>
  );
}
