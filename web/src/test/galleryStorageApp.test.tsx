import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../api/client';
import { GalleryPage } from '../pages/GalleryPage';
import { StoragePage } from '../pages/StoragePage';
import { AppShell } from '../App';

function renderQuery(ui: React.ReactNode) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return {
    queryClient,
    ...render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter>{ui}</MemoryRouter>
      </QueryClientProvider>,
    ),
  };
}

describe('GalleryPage', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('caps concurrent previews at 2, revokes Blob URLs on unmount, resets cursor on filter change, and bounds original download', async () => {
    const user = userEvent.setup();
    let activePreviews = 0;
    let maxObservedPreviews = 0;
    const releaseFns: Array<() => void> = [];

    const createdUrls: string[] = [];
    const revokedUrls: string[] = [];
    const origCreateObjectURL = URL.createObjectURL;
    const origRevokeObjectURL = URL.revokeObjectURL;
    URL.createObjectURL = vi.fn(() => {
      const u = `blob:test-${createdUrls.length + 1}`;
      createdUrls.push(u);
      return u;
    });
    URL.revokeObjectURL = vi.fn((u: string) => {
      revokedUrls.push(u);
    });

    const items = [1, 2, 3, 4].map(i => ({
      receipt_id: `00000000-0000-4000-8000-00000000000${i}`,
      image_id: `10000000-0000-4000-8000-00000000000${i}`,
      device_id: '20000000-0000-4000-8000-000000000001',
      filename: `IMG_${i}.jpg`,
      folder: 'DCIM/Camera',
      captured_at: null,
      backed_up_at: `2026-12-04T12:0${i}:00Z`,
      mime_type: 'image/jpeg',
      width: 400,
      height: 300,
      size_bytes: 2048,
    }));

    const galleryRequests: string[] = [];
    let releaseDownload: (() => void) | null = null;
    let downloadCalls = 0;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/admin/devices')) {
        return new Response(JSON.stringify({ items: [], next_cursor: null }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.includes('/admin/gallery')) {
        galleryRequests.push(url);
        return new Response(JSON.stringify({ items, next_cursor: 'page-2-cursor' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.includes('/preview')) {
        activePreviews += 1;
        maxObservedPreviews = Math.max(maxObservedPreviews, activePreviews);
        await new Promise<void>(resolve => {
          releaseFns.push(() => {
            activePreviews -= 1;
            resolve();
          });
        });
        return new Response(new Blob(['jpeg-preview'], { type: 'image/jpeg' }), {
          status: 200,
          headers: { 'Content-Type': 'image/jpeg' },
        });
      }
      if (url.includes('/original')) {
        downloadCalls += 1;
        await new Promise<void>(resolve => {
          releaseDownload = resolve;
        });
        return new Response(new Blob(['exact-bytes'], { type: 'image/jpeg' }), {
          status: 200,
          headers: { 'Content-Type': 'image/jpeg', 'Content-Length': '11' },
        });
      }
      return new Response('{}', { status: 404 });
    });

    try {
      const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
      const { unmount } = renderQuery(<GalleryPage apiClient={client} enabled />);

      expect(await screen.findByText('IMG_1.jpg')).toBeInTheDocument();

      // Wait for first batch of 2 concurrent previews to reach flight
      await waitFor(() => expect(releaseFns.length).toBe(2));
      expect(maxObservedPreviews).toBeLessThanOrEqual(2);

      // Release all 4 previews sequentially
      while (releaseFns.length > 0 || createdUrls.length < 4) {
        if (releaseFns.length > 0) {
          await act(async () => {
            releaseFns.shift()!();
          });
        } else {
          await waitFor(() => expect(releaseFns.length).toBeGreaterThan(0));
        }
      }
      expect(maxObservedPreviews).toBeLessThanOrEqual(2);
      expect(createdUrls.length).toBe(4);

      // Move to page 2 -> cursor included, then changing filter resets cursor back to null!
      await user.click(screen.getByRole('button', { name: /Next page/i }));
      await waitFor(() => expect(galleryRequests.some(u => u.includes('cursor=page-2-cursor'))).toBe(true));

      await user.type(screen.getByLabelText(/Filename contains/i), 'IMG_1');
      await user.click(screen.getByRole('button', { name: /Apply filters/i }));
      await waitFor(() => {
        const last = galleryRequests[galleryRequests.length - 1];
        expect(last).toContain('q=IMG_1');
        expect(last).not.toContain('cursor=');
      });

      // Click Download original twice while first in-flight -> capped at 1 concurrent original download
      const downloadButtons = screen.getAllByRole('button', { name: /Download original/i });
      await user.click(downloadButtons[0]);
      await waitFor(() => expect(downloadCalls).toBe(1));
      await user.click(downloadButtons[1]);
      expect(downloadCalls).toBe(1);

      await act(async () => {
        releaseDownload!();
      });
      await waitFor(() => expect(revokedUrls.length).toBeGreaterThanOrEqual(1));

      unmount();
      // Every preview blob URL revoked cleanly on unmount
      expect(revokedUrls.length).toBeGreaterThanOrEqual(5);
    } finally {
      URL.createObjectURL = origCreateObjectURL;
      URL.revokeObjectURL = origRevokeObjectURL;
    }
  });

  it('skips offscreen preview fetches until intersecting and blocks integrity_hold items', async () => {
    const callbacks = new Map<Element, (entries: IntersectionObserverEntry[]) => void>();
    const origIO = globalThis.IntersectionObserver;
    class FakeIO {
      private cb: (entries: IntersectionObserverEntry[]) => void;
      constructor(cb: (entries: IntersectionObserverEntry[]) => void) {
        this.cb = cb;
      }
      observe(el: Element) {
        callbacks.set(el, this.cb);
      }
      disconnect() {}
      unobserve() {}
      takeRecords() {
        return [];
      }
    }
    globalThis.IntersectionObserver = FakeIO as unknown as typeof IntersectionObserver;

    const previewRequestedIds: string[] = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/admin/devices')) {
        return new Response(JSON.stringify({ items: [], next_cursor: null }), { status: 200 });
      }
      if (url.includes('/admin/gallery')) {
        return new Response(
          JSON.stringify({
            items: [
              {
                receipt_id: '00000000-0000-4000-8000-000000000010',
                image_id: '20000000-0000-4000-8000-000000000010',
                device_id: '30000000-0000-4000-8000-000000000001',
                filename: 'corrupt.jpg',
                folder: null,
                captured_at: null,
                backed_up_at: '2026-12-04T12:00:00Z',
                mime_type: 'image/jpeg',
                width: 100,
                height: 100,
                size_bytes: 512,
              },
            ],
            next_cursor: null,
          }),
          { status: 200 },
        );
      }
      if (url.includes('/preview')) {
        previewRequestedIds.push(url);
        return new Response(
          JSON.stringify({ error: { code: 'integrity_hold', message: 'corrupt', request_id: 'ih-1' } }),
          { status: 409, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response('{}', { status: 404 });
    });

    try {
      const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
      renderQuery(<GalleryPage apiClient={client} enabled />);

      expect(await screen.findByText('corrupt.jpg')).toBeInTheDocument();
      // Offscreen tile: ZERO preview requests sent until IntersectionObserver triggers
      expect(previewRequestedIds.length).toBe(0);

      await act(async () => {
        for (const [el, cb] of callbacks.entries()) {
          cb([{ isIntersecting: true, target: el } as IntersectionObserverEntry]);
        }
      });

      expect(await screen.findByText(/Integrity hold — unavailable/i)).toBeInTheDocument();
      expect(screen.getByText(/Original unavailable \(integrity hold\)/i)).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /Download original/i })).not.toBeInTheDocument();
    } finally {
      globalThis.IntersectionObserver = origIO;
    }
  });
});

describe('StoragePage', () => {
  it('reloads current server version on 409 conflict before allowing resubmit', async () => {
    const user = userEvent.setup();
    let settingsVersion = 3;
    const submittedVersions: number[] = [];

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/admin/storage')) {
        return new Response(
          JSON.stringify({
            total_bytes: 30_000_000_000,
            available_bytes: 12_000_000_000,
            original_bytes: 1_000_000_000,
            preview_bytes: 10_000_000,
            temp_bytes: 0,
            quota_bytes: 18_000_000_000,
            reserve_bytes: 4_000_000_000,
            max_file_bytes: 67_108_864,
            effective_headroom_bytes: 8_000_000_000,
            owner_accepting: true,
            accepting: true,
            reason: 'ok',
            measured_at: '2026-12-04T20:00:00Z',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/admin/settings') && (!init?.method || init.method === 'GET')) {
        return new Response(
          JSON.stringify({
            quota_bytes: 18_000_000_000,
            reserve_bytes: 4_000_000_000,
            max_file_bytes: 67_108_864,
            accepting: true,
            version: settingsVersion,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/admin/settings') && init?.method === 'PUT') {
        const parsed = JSON.parse(String(init.body)) as { version: number };
        submittedVersions.push(parsed.version);
        if (parsed.version === 3) {
          settingsVersion = 4;
          return new Response(
            JSON.stringify({ error: { code: 'version_conflict', message: 'stale version', request_id: 'c1' } }),
            { status: 409, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response(
          JSON.stringify({
            quota_bytes: 18_000_000_000,
            reserve_bytes: 4_000_000_000,
            max_file_bytes: 67_108_864,
            accepting: true,
            version: 5,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response('{}', { status: 404 });
    });

    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
    renderQuery(<StoragePage apiClient={client} enabled />);

    expect(await screen.findByText(/Policy version 3/i)).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Save policy/i }));
    expect(await screen.findByText(/reloaded version 4/i)).toBeInTheDocument();
    expect(await screen.findByText(/Policy version 4/i)).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Save policy/i }));
    expect(await screen.findByText(/Saved policy version 5/i)).toBeInTheDocument();
    expect(submittedVersions).toEqual([3, 4]);
  });
});

describe('AppShell navigation and disconnect', () => {
  it('stays disconnected when a health response arrives late', async () => {
    const user = userEvent.setup();
    let finishHealth!: (response: Response) => void;
    const health = new Promise<Response>(resolve => { finishHealth = resolve; });
    const fetchMock = vi.fn(async (input: RequestInfo | URL) =>
      input.toString().endsWith('/health') ? health : new Response('{}', { status: 404 }),
    );
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
    renderQuery(<AppShell apiClient={client} />);

    await user.click(screen.getByRole('button', { name: 'Disconnect' }));
    await act(async () => {
      finishHealth(new Response(JSON.stringify({ state: 'ready' })));
      await health;
    });
    expect(screen.getByRole('button', { name: 'Connect' })).toBeInTheDocument();
  });

  it('removes a visible invitation after an admin request is denied', async () => {
    const user = userEvent.setup();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = input.toString();
      if (url.endsWith('/health')) return Response.json({ state: 'ready' });
      if (url.includes('/admin/devices')) return Response.json({ items: [], next_cursor: null });
      if (url.endsWith('/admin/invitations')) {
        return Response.json({ invite: 'private-invitation', expires_at: '2026-12-10T10:00:00Z' });
      }
      return new Response('{}', { status: 403 });
    });
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
    const queryClient = new QueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={['/devices']}>
          <AppShell apiClient={client} />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    await user.type(screen.getByLabelText('Tailnet peer ID'), 'test-node');
    await user.click(screen.getByRole('button', { name: /issue invitation/i }));
    expect(await screen.findByText('private-invitation')).toBeInTheDocument();
    await act(async () => {
      await expect(client.fetchOverview()).rejects.toMatchObject({ status: 403 });
    });
    expect(screen.queryByText('private-invitation')).toBeNull();
    expect(screen.getByRole('button', { name: 'Connect' })).toBeInTheDocument();
  });

  it('clears cached data cleanly when disconnecting', async () => {
    const user = userEvent.setup();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/health')) {
        return new Response(JSON.stringify({ state: 'ready', time: '2026-12-04T20:00:00Z' }), { status: 200 });
      }
      if (url.endsWith('/admin/overview')) {
        return new Response(
          JSON.stringify({
            device_count: 1,
            recent_device_count: 1,
            verified_image_count: 7,
            original_bytes: 1024,
            effective_headroom_bytes: 1000000,
            last_success_at: '2026-12-04T20:00:00Z',
            health: 'ready',
            as_of: '2026-12-04T20:00:00Z',
          }),
          { status: 200 },
        );
      }
      return new Response('{}', { status: 404 });
    });

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock, onRoleFailure: () => queryClient.clear() });

    render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={['/overview']}>
          <AppShell apiClient={client} />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    expect(await screen.findByText('7')).toBeInTheDocument();
    expect(queryClient.getQueryCache().getAll().length).toBeGreaterThan(0);

    await user.click(screen.getByRole('button', { name: /Disconnect/i }));
    await waitFor(() => expect(queryClient.getQueryCache().getAll().length).toBe(0));
    expect(screen.getByRole('button', { name: /Connect/i })).toBeInTheDocument();
  });

  it('opens individual photo zoom page and updates zoom level', async () => {
    const user = userEvent.setup();
    const createdUrls: string[] = [];
    const revokedUrls: string[] = [];
    vi.spyOn(URL, 'createObjectURL').mockImplementation(() => {
      const next = `blob:zoom-${createdUrls.length + 1}`;
      createdUrls.push(next);
      return next;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(u => {
      revokedUrls.push(u);
    });

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/health')) {
        return new Response(JSON.stringify({ state: 'ready', time: '2026-12-04T20:00:00Z' }), { status: 200 });
      }
      if (url.endsWith('/admin/devices?limit=100')) {
        return new Response(JSON.stringify({ items: [], next_cursor: null }), { status: 200 });
      }
      if (url.includes('/admin/gallery?')) {
        return new Response(
          JSON.stringify({
            items: [
              {
                image_id: 'img-zoom-1',
                device_id: 'dev-1',
                filename: 'sunset.webp',
                folder: 'DCIM/Camera',
                captured_at: '2026-12-04T12:00:00Z',
                backed_up_at: '2026-12-04T12:01:00Z',
                size_bytes: 2048,
                mime_type: 'image/webp',
                width: 1920,
                height: 1080,
                sha256: 'abc',
                integrity: 'verified',
              },
            ],
            next_cursor: null,
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/admin/images/img-zoom-1/preview')) {
        return new Response(new Blob(['p'], { type: 'image/jpeg' }), { status: 200 });
      }
      if (url.endsWith('/admin/images/img-zoom-1/original')) {
        return new Response(new Blob(['full'], { type: 'image/webp' }), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });

    const { unmount } = render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={['/gallery']}>
          <AppShell apiClient={client} />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    const zoomLink = await screen.findByRole('link', { name: 'Zoom' });
    await user.click(zoomLink);

    expect(await screen.findByRole('heading', { name: 'sunset.webp' })).toBeInTheDocument();
    expect(await screen.findByRole('img', { name: 'sunset.webp' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '100%' })).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Zoom in' }));
    expect(screen.getByRole('button', { name: '125%' })).toBeInTheDocument();

    unmount();
    expect(revokedUrls.length).toBeGreaterThan(0);
  });

  it('shows total image and page counts and supports image-wise and page-wise deletion', async () => {
    const user = userEvent.setup();
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:del-preview');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

    let items = [
      {
        receipt_id: 'rec-1',
        image_id: 'img-del-1',
        device_id: 'dev-1',
        filename: 'one.webp',
        folder: 'DCIM/Camera',
        captured_at: '2026-12-04T12:00:00Z',
        backed_up_at: '2026-12-04T12:01:00Z',
        size_bytes: 1024,
        mime_type: 'image/webp',
        width: 800,
        height: 600,
      },
      {
        receipt_id: 'rec-2',
        image_id: 'img-del-2',
        device_id: 'dev-1',
        filename: 'two.webp',
        folder: 'DCIM/Camera',
        captured_at: '2026-12-04T12:02:00Z',
        backed_up_at: '2026-12-04T12:03:00Z',
        size_bytes: 2048,
        mime_type: 'image/webp',
        width: 800,
        height: 600,
      },
    ];
    let totalCount = 85;
    const deletedSingles: string[] = [];
    const deletedBatches: string[][] = [];

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/health')) {
        return new Response(JSON.stringify({ state: 'ready', time: '2026-12-04T20:00:00Z' }), { status: 200 });
      }
      if (url.endsWith('/admin/devices?limit=100')) {
        return new Response(JSON.stringify({ items: [], next_cursor: null }), { status: 200 });
      }
      if (url.includes('/admin/gallery?')) {
        return new Response(
          JSON.stringify({
            items,
            next_cursor: null,
            total_count: totalCount,
          }),
          { status: 200 },
        );
      }
      if (url.includes('/preview')) {
        return new Response(new Blob(['p'], { type: 'image/jpeg' }), { status: 200 });
      }
      if (url.endsWith('/admin/images/img-del-1') && init?.method === 'DELETE') {
        deletedSingles.push('img-del-1');
        items = items.filter(i => i.image_id !== 'img-del-1');
        totalCount -= 1;
        return new Response(JSON.stringify({ deleted_count: 1, deleted_ids: ['img-del-1'] }), { status: 200 });
      }
      if (url.endsWith('/admin/images/batch-delete') && init?.method === 'POST') {
        const parsed = JSON.parse(String(init.body ?? '{}')) as { image_ids: string[] };
        deletedBatches.push(parsed.image_ids);
        items = [];
        totalCount = 0;
        return new Response(
          JSON.stringify({ deleted_count: parsed.image_ids.length, deleted_ids: parsed.image_ids }),
          { status: 200 },
        );
      }
      return new Response('{}', { status: 404 });
    });

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });

    render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={['/gallery']}>
          <AppShell apiClient={client} />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    expect(await screen.findByText('85 images • 3 pages')).toBeInTheDocument();
    expect(screen.getByText('Page 1 of 3 (40/page) · 85 total')).toBeInTheDocument();

    const deleteButtons = screen.getAllByRole('button', { name: 'Delete' });
    await user.click(deleteButtons[0]);
    expect(deletedSingles).toEqual(['img-del-1']);

    const deletePageBtn = await screen.findByRole('button', { name: 'Delete all on this page (1)' });
    await user.click(deletePageBtn);
    expect(deletedBatches).toEqual([['img-del-2']]);
  });

  it('renders synced contacts and call logs in Contacts section', async () => {
    const user = userEvent.setup();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/health')) {
        return new Response(JSON.stringify({ state: 'ready', time: '2026-12-04T20:00:00Z' }), { status: 200 });
      }
      if (url.includes('/admin/devices')) {
        return new Response(
          JSON.stringify({
            items: [{ id: 'dev-1', display_name: 'Pixel 9' }],
            next_cursor: null,
          }),
          { status: 200 },
        );
      }
      if (url.includes('/admin/contacts')) {
        return new Response(
          JSON.stringify({
            items: [
              {
                id: 'c-row-1',
                device_id: 'dev-1',
                device_name: 'Pixel 9',
                contact_key: 'contact:1',
                display_name: 'Alice Smith',
                phone_numbers: ['+15550100'],
                emails: ['alice@example.com'],
                updated_at: '2026-12-20T12:00:00Z',
              },
            ],
            next_cursor: null,
            total_count: 1,
          }),
          { status: 200 },
        );
      }
      if (url.includes('/admin/call-logs')) {
        return new Response(
          JSON.stringify({
            items: [
              {
                id: 'cl-row-1',
                device_id: 'dev-1',
                device_name: 'Pixel 9',
                call_key: 'call:1',
                phone_number: '+15550199',
                contact_name: 'Bob Jones',
                call_type: 'missed',
                called_at: '2026-12-20T12:05:00Z',
                duration_sec: 0,
              },
            ],
            next_cursor: null,
            total_count: 1,
          }),
          { status: 200 },
        );
      }
      return new Response('{}', { status: 404 });
    });

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });

    render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={['/contacts']}>
          <AppShell apiClient={client} />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    expect(await screen.findByText('Alice Smith')).toBeInTheDocument();
    expect(screen.getByText('+15550100')).toBeInTheDocument();
    expect(screen.getByText('alice@example.com')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Call Logs/i }));
    expect(await screen.findByText('Bob Jones')).toBeInTheDocument();
    expect(screen.getByText('missed')).toBeInTheDocument();
  });
});
