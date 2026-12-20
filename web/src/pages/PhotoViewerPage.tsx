import { useEffect, useRef, useState } from 'react';
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom';
import { useQueryClient } from '@tanstack/react-query';
import { ApiClient, ApiClientError } from '../api/client';
import type { GalleryItemDto } from '../api/types';
import { downloadOriginalFromApi } from '../utils/download';
import { formatBytes, formatTimestamp } from '../utils/format';

type PhotoViewerPageProps = {
  apiClient: ApiClient;
  enabled: boolean;
};

type ViewerLocationState = {
  item?: GalleryItemDto;
} | null;

const MIN_ZOOM = 0.5;
const MAX_ZOOM = 4;
const ZOOM_STEP = 0.25;

export function PhotoViewerPage({ apiClient, enabled }: PhotoViewerPageProps) {
  const { imageId = '' } = useParams<{ imageId: string }>();
  const location = useLocation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const item = (location.state as ViewerLocationState)?.item;

  const [imageUrl, setImageUrl] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [zoom, setZoom] = useState(1);
  const [downloading, setDownloading] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [downloadError, setDownloadError] = useState<string | null>(null);
  const blobUrlRef = useRef<string | null>(null);

  useEffect(() => {
    setZoom(1);
    setErrorMsg(null);

    if (!enabled || !imageId) {
      setLoading(false);
      return;
    }

    const controller = new AbortController();
    setLoading(true);

    const load = async () => {
      try {
        const resp = await apiClient.fetchOriginalResponse(imageId, controller.signal);
        const blob = await resp.blob();
        if (controller.signal.aborted) return;
        const url = URL.createObjectURL(blob);
        if (blobUrlRef.current) {
          URL.revokeObjectURL(blobUrlRef.current);
        }
        blobUrlRef.current = url;
        setImageUrl(url);
      } catch (err) {
        if (controller.signal.aborted) return;
        if (err instanceof ApiClientError && err.kind === 'integrity_hold') {
          setErrorMsg('This image failed integrity verification and is blocked on the server.');
        } else {
          setErrorMsg(err instanceof Error ? err.message : 'Unable to load full image.');
        }
      } finally {
        if (!controller.signal.aborted) {
          setLoading(false);
        }
      }
    };

    void load();

    return () => {
      controller.abort();
      if (blobUrlRef.current) {
        URL.revokeObjectURL(blobUrlRef.current);
        blobUrlRef.current = null;
      }
      setImageUrl(null);
    };
  }, [apiClient, enabled, imageId]);

  const handleZoomIn = () => setZoom(z => Math.min(MAX_ZOOM, Number((z + ZOOM_STEP).toFixed(2))));
  const handleZoomOut = () => setZoom(z => Math.max(MIN_ZOOM, Number((z - ZOOM_STEP).toFixed(2))));
  const handleResetZoom = () => setZoom(1);

  const handleDownload = async () => {
    if (!imageId || downloading) return;
    setDownloading(true);
    setDownloadError(null);
    try {
      const controller = new AbortController();
      await downloadOriginalFromApi(
        apiClient,
        imageId,
        item?.mime_type ?? 'image/webp',
        controller.signal,
      );
    } catch (err) {
      setDownloadError(err instanceof Error ? err.message : 'Download failed.');
    } finally {
      setDownloading(false);
    }
  };

  if (!enabled) {
    return (
      <section className="rounded-xl border border-slate-200 bg-white p-6">
        <h2 className="text-lg font-semibold text-slate-900">Photo Viewer</h2>
        <p className="mt-2 text-sm text-slate-600">Connect to your private tailnet server to view photos.</p>
      </section>
    );
  }

  return (
    <section className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-200 bg-white p-4">
        <div className="flex items-center gap-3">
          <Link
            to="/gallery"
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50"
          >
            Back to Gallery
          </Link>
          <div>
            <h2 className="text-base font-semibold text-slate-900">
              {item?.filename ?? `Photo ${imageId}`}
            </h2>
            {item ? (
              <p className="text-xs text-slate-500">
                {item.folder ?? 'Root folder'} · {item.width}×{item.height} · {formatBytes(item.size_bytes)} ·{' '}
                {item.captured_at
                  ? `Captured ${formatTimestamp(item.captured_at)}`
                  : `Backed up ${formatTimestamp(item.backed_up_at)}`}
              </p>
            ) : null}
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={handleZoomOut}
            disabled={zoom <= MIN_ZOOM}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
          >
            Zoom out
          </button>
          <button
            type="button"
            onClick={handleResetZoom}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700"
          >
            {Math.round(zoom * 100)}%
          </button>
          <button
            type="button"
            onClick={handleZoomIn}
            disabled={zoom >= MAX_ZOOM}
            className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 disabled:opacity-45"
          >
            Zoom in
          </button>
          <button
            type="button"
            disabled={downloading || deleting}
            onClick={() => void handleDownload()}
            className="rounded-lg bg-slate-900 px-3.5 py-1.5 text-sm font-medium text-white disabled:opacity-45"
          >
            {downloading ? 'Downloading…' : 'Download original'}
          </button>
          <button
            type="button"
            disabled={deleting || downloading}
            onClick={() => {
              if (!imageId || deleting) return;
              const confirmed = window.confirm(
                `Permanently delete "${item?.filename ?? imageId}" from the server? This cannot be undone.`,
              );
              if (!confirmed) return;
              setDeleting(true);
              setDownloadError(null);
              void apiClient
                .deleteImage(imageId)
                .then(async () => {
                  await Promise.all([
                    queryClient.invalidateQueries({ queryKey: ['admin', 'gallery'] }),
                    queryClient.invalidateQueries({ queryKey: ['admin', 'overview'] }),
                    queryClient.invalidateQueries({ queryKey: ['admin', 'storage'] }),
                  ]);
                  navigate('/gallery', { replace: true });
                })
                .catch(err => {
                  setDownloadError(err instanceof Error ? err.message : 'Failed to delete image.');
                  setDeleting(false);
                });
            }}
            className="rounded-lg border border-red-300 bg-red-50 px-3.5 py-1.5 text-sm font-medium text-red-700 hover:bg-red-100 disabled:opacity-45"
          >
            {deleting ? 'Deleting…' : 'Delete'}
          </button>
        </div>
      </div>

      {downloadError ? (
        <div className="rounded-xl border border-red-200 bg-red-50 p-3 text-sm text-red-900">
          {downloadError}
        </div>
      ) : null}

      <div
        className="flex min-h-[70vh] items-center justify-center overflow-auto rounded-xl border border-slate-200 bg-slate-950 p-4"
        onWheel={e => {
          if (e.deltaY < 0) {
            handleZoomIn();
          } else if (e.deltaY > 0) {
            handleZoomOut();
          }
        }}
      >
        {loading ? (
          <p className="text-sm text-slate-300">Loading full-resolution image…</p>
        ) : errorMsg ? (
          <p className="rounded-lg bg-red-950/80 px-4 py-3 text-sm text-red-200">{errorMsg}</p>
        ) : imageUrl ? (
          <img
            src={imageUrl}
            alt={item?.filename ?? `Photo ${imageId}`}
            onClick={() => setZoom(z => (z === 1 ? 2 : 1))}
            style={{
              transform: `scale(${zoom})`,
              transformOrigin: 'center center',
            }}
            className="max-h-[75vh] max-w-full cursor-zoom-in rounded object-contain transition-transform duration-150"
          />
        ) : null}
      </div>
    </section>
  );
}
