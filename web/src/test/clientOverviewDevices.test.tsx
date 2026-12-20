import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiClientError, validateApiBaseUrl } from '../api/client';
import { OverviewPage } from '../pages/OverviewPage';
import { DevicesPage } from '../pages/DevicesPage';

function renderWithQuery(ui: React.ReactNode, initialRoute = '/overview') {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return {
    queryClient,
    ...render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={[initialRoute]}>
          <Routes>
            <Route path="/overview" element={ui} />
            <Route path="/devices" element={ui} />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    ),
  };
}

describe('ApiClient', () => {
  it('validates HTTPS API origins strictly and supports empty same-origin fallback', () => {
    expect(validateApiBaseUrl(undefined)).toBe('');
    expect(validateApiBaseUrl('   ')).toBe('');
    expect(validateApiBaseUrl('https://photos.tailnet.ts.net:8443')).toBe('https://photos.tailnet.ts.net:8443');
    expect(() => validateApiBaseUrl('http://photos.tailnet.ts.net:8443')).toThrow();
    expect(() => validateApiBaseUrl('https://*.vercel.app')).toThrow();
    expect(() => validateApiBaseUrl('https://photos.tailnet.ts.net:8443/api/v1')).toThrow();
  });

  it('attaches admin header, omits credentials, refuses redirects, and triggers role failure callback on 403', async () => {
    const onRoleFailure = vi.fn();
    const fetchMock = vi.fn().mockResolvedValueOnce(
      new Response(JSON.stringify({ error: { code: 'forbidden', message: 'not owner', request_id: 'r1' } }), {
        status: 403,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    const client = new ApiClient({ baseUrl: 'https://photos.test.ts.net:8443', fetchImpl: fetchMock, onRoleFailure });

    await expect(client.fetchOverview()).rejects.toBeInstanceOf(ApiClientError);
    expect(onRoleFailure).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('https://photos.test.ts.net:8443/api/v1/admin/overview');
    expect(init.credentials).toBe('omit');
    expect(init.redirect).toBe('error');
    expect((init.headers as Record<string, string>)['X-Private-Photos-Client']).toBe('admin-v1');
  });

  it('does not retry POST/PUT mutations on 503', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ error: { code: 'unavailable', message: 'busy', request_id: 'r2' } }), {
        status: 503,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
    await expect(client.createInvitation('phone-1')).rejects.toThrow();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});

describe('OverviewPage', () => {
  it('shows No backups yet when null, labels 24h recent devices, and avoids fake zeros on failure', async () => {
    const fetchMock = vi.fn().mockResolvedValueOnce(
      new Response(
        JSON.stringify({
          device_count: 2,
          recent_device_count: 1,
          verified_image_count: 12,
          original_bytes: 5242880,
          effective_headroom_bytes: 10737418240,
          last_success_at: null,
          health: 'ready',
          as_of: '2026-12-04T20:00:00Z',
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      ),
    );
    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
    renderWithQuery(<OverviewPage apiClient={client} enabled />);

    expect(await screen.findByText('No backups yet')).toBeInTheDocument();
    expect(screen.getByText(/Active within 24h/i)).toBeInTheDocument();
    expect(screen.getByText('12')).toBeInTheDocument();
    expect(screen.queryByText(/\bonline\b/i)).not.toBeInTheDocument();

    const failFetch = vi.fn().mockRejectedValue(new TypeError('Failed to fetch'));
    const failClient = new ApiClient({ baseUrl: 'https://photos.test.ts.net:8443', fetchImpl: failFetch });
    renderWithQuery(<OverviewPage apiClient={failClient} enabled />);
    expect(await screen.findByText(/Overview metrics unavailable/i)).toBeInTheDocument();
  });
});

describe('DevicesPage', () => {
  it('renders exact contact times without claiming online, issues invite, and requires confirmation to revoke', async () => {
    const user = userEvent.setup();
    const deviceUuid = '11111111-1111-4111-8111-111111111111';
    const staleIso = '2020-01-01T00:00:00Z';

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/admin/devices') && (!init?.method || init.method === 'GET')) {
        return new Response(
          JSON.stringify({
            items: [
              {
                id: deviceUuid,
                display_name: 'Pixel 9 <test>',
                android_version: '15',
                app_version: '0.1.0',
                enrolled_at: '2026-12-01T10:00:00Z',
                last_seen_at: staleIso,
                last_success_at: null,
                auth_status: 'active',
                revoked_at: null,
                completed_count: 5,
                reported_state: 'enabled',
                reported_pending: 0,
                reported_blocked: 1,
                reported_error: 'original_unavailable',
                reported_at: staleIso,
              },
            ],
            next_cursor: 'cur-2',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith('/admin/invitations') && init?.method === 'POST') {
        return new Response(
          JSON.stringify({ invite: 'secret-invite-xyz', expires_at: '2026-12-04T20:40:00Z', peer_id: 'pixel-2' }),
          { status: 201, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.endsWith(`/admin/devices/${deviceUuid}/revocation`) && init?.method === 'PUT') {
        return new Response(
          JSON.stringify({
            id: deviceUuid,
            display_name: 'Pixel 9 <test>',
            android_version: '15',
            app_version: '0.1.0',
            enrolled_at: '2026-12-01T10:00:00Z',
            last_seen_at: staleIso,
            last_success_at: null,
            auth_status: 'revoked',
            revoked_at: '2026-12-04T20:35:00Z',
            completed_count: 5,
            reported_state: 'enabled',
            reported_pending: 0,
            reported_blocked: 1,
            reported_error: 'original_unavailable',
            reported_at: staleIso,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response('{}', { status: 404 });
    });

    const client = new ApiClient({ baseUrl: '', fetchImpl: fetchMock });
    renderWithQuery(<DevicesPage apiClient={client} enabled />, '/devices');

    expect(await screen.findByText('Pixel 9 <test>')).toBeInTheDocument();
    expect(screen.getByText('Photos uploaded')).toBeInTheDocument();
    expect(screen.getByText('5')).toBeInTheDocument();
    expect(screen.getByText(/Over 24h ago/i)).toBeInTheDocument();
    expect(screen.queryByText(/\bonline\b/i)).not.toBeInTheDocument();

    // Issue invite
    await user.type(screen.getByLabelText(/Tailnet peer ID/i), 'pixel-2');
    await user.click(screen.getByRole('button', { name: /Issue invitation/i }));
    expect(await screen.findByText('secret-invite-xyz')).toBeInTheDocument();

    // Revoke requires explicit target confirmation before issuing PUT
    await user.click(screen.getByRole('button', { name: /^Revoke$/i }));
    expect(fetchMock.mock.calls.some(([, init]) => init?.method === 'PUT')).toBe(false);
    expect(screen.getByText(/Confirm revoke \(suspend\)/i)).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Confirm revoke/i }));
    await waitFor(() => {
      expect(fetchMock.mock.calls.some(([, init]) => init?.method === 'PUT')).toBe(true);
    });

    // Remove requires explicit confirmation before issuing DELETE
    await user.click(screen.getByRole('button', { name: /^Remove$/i }));
    expect(screen.getByText(/Confirm permanent removal/i)).toBeInTheDocument();
  });
});
