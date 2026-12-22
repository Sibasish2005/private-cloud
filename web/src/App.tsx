import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { QueryClient, QueryClientProvider, useQueryClient } from '@tanstack/react-query';
import { BrowserRouter, NavLink, Navigate, Route, Routes } from 'react-router-dom';
import { ApiClient, ApiClientError } from './api/client';
import { ContactsPage } from './pages/ContactsPage';
import { DevicesPage } from './pages/DevicesPage';
import { GalleryPage } from './pages/GalleryPage';
import { OverviewPage } from './pages/OverviewPage';
import { PhotoViewerPage } from './pages/PhotoViewerPage';
import { StoragePage } from './pages/StoragePage';

export function AppShell({ apiClient }: { apiClient: ApiClient }) {
  const queryClient = useQueryClient();
  const [connected, setConnected] = useState(true);
  const [healthLabel, setHealthLabel] = useState<string>('Checking connection…');
  const [diagnosticMsg, setDiagnosticMsg] = useState<string | null>(null);
  const [connecting, setConnecting] = useState(false);
  const healthRequest = useRef<AbortController | null>(null);

  const disconnect = useCallback((label: string, diagnostic: string | null = null) => {
    healthRequest.current?.abort();
    healthRequest.current = null;
    setConnecting(false);
    setConnected(false);
    setHealthLabel(label);
    setDiagnosticMsg(diagnostic);
    void queryClient.cancelQueries();
    queryClient.clear();
  }, [queryClient]);

  const probeHealth = useCallback(
    async (userInitiated: boolean) => {
      healthRequest.current?.abort();
      const request = new AbortController();
      healthRequest.current = request;
      setConnecting(true);
      setDiagnosticMsg(null);
      try {
        const res = await apiClient.fetchHealth(request.signal);
        if (healthRequest.current !== request) return;
        setConnected(true);
        setHealthLabel(`Private API ${res.state}`);
      } catch (err) {
        if (healthRequest.current !== request) return;
        if (err instanceof ApiClientError && err.kind === 'role_or_auth') {
          disconnect('Access denied', err.message);
        } else if (err instanceof ApiClientError && err.kind === 'network_or_lna') {
          if (userInitiated) {
            disconnect('Private path unreachable', err.message);
            return;
          }
          setHealthLabel('Private path unreachable');
          setDiagnosticMsg(err.message);
        } else {
          setHealthLabel('Health check error');
          setDiagnosticMsg(err instanceof Error ? err.message : 'Connection failed');
        }
      } finally {
        if (healthRequest.current === request) {
          healthRequest.current = null;
          setConnecting(false);
        }
      }
    },
    [apiClient, disconnect],
  );

  useEffect(() => {
    const unsubscribe = apiClient.subscribeToRoleFailure(() => {
      disconnect('Access denied', 'This node is not authorized to access the private dashboard.');
    });
    void probeHealth(false);
    return () => {
      unsubscribe();
      healthRequest.current?.abort();
      healthRequest.current = null;
    };
  }, [apiClient, disconnect, probeHealth]);

  const destLabel = apiClient.baseUrl || 'Same-origin private HTTPS';

  return (
    <div className="min-h-screen bg-slate-50 text-slate-900">
      <header className="border-b border-slate-200 bg-white">
        <div className="mx-auto flex max-w-6xl flex-wrap items-center justify-between gap-4 px-4 py-4">
          <div>
            <h1 className="text-xl font-bold text-slate-900">Private Photos</h1>
            <p className="text-xs text-slate-500">
              Destination: <span className="font-mono">{destLabel}</span> · {healthLabel}
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {!connected ? (
              <button
                type="button"
                disabled={connecting}
                onClick={() => void probeHealth(true)}
                className="rounded-lg bg-slate-900 px-3.5 py-1.5 text-sm font-medium text-white disabled:opacity-45"
              >
                Connect
              </button>
            ) : (
              <>
                <button
                  type="button"
                  disabled={connecting}
                  onClick={() => void probeHealth(true)}
                  className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700"
                >
                  Check connection
                </button>
                <button
                  type="button"
                  onClick={() => disconnect('Disconnected')}
                  className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700"
                >
                  Disconnect
                </button>
              </>
            )}
          </div>
        </div>

        <nav className="mx-auto flex max-w-6xl gap-1 px-4 pb-2">
          {[
            { to: '/overview', label: 'Overview' },
            { to: '/devices', label: 'Devices' },
            { to: '/gallery', label: 'Gallery' },
            { to: '/contacts', label: 'Contacts' },
            { to: '/storage', label: 'Storage' },
          ].map(tab => (
            <NavLink
              key={tab.to}
              to={tab.to}
              className={({ isActive }) =>
                `rounded-lg px-3 py-1.5 text-sm font-medium ${
                  isActive
                    ? 'bg-slate-900 text-white'
                    : 'text-slate-600 hover:bg-slate-100 hover:text-slate-900'
                }`
              }
            >
              {tab.label}
            </NavLink>
          ))}
        </nav>
      </header>

      <main className="mx-auto max-w-6xl space-y-4 px-4 py-6">
        {diagnosticMsg ? (
          <div className="rounded-xl border border-amber-300 bg-amber-50 p-4 text-sm text-amber-950">
            <p className="font-semibold">Private network diagnostic</p>
            <p className="mt-1">{diagnosticMsg}</p>
          </div>
        ) : null}

        {!connected ? (
          <section className="rounded-xl border border-slate-200 bg-white p-6">
            <h2 className="text-lg font-semibold text-slate-900">Disconnected</h2>
            <p className="mt-2 text-sm text-slate-600">
              In-memory cache cleared. Select Connect to verify private server reachability and load dashboard views.
            </p>
          </section>
        ) : (
          <Routes>
            <Route path="/" element={<Navigate to="/overview" replace />} />
            <Route path="/overview" element={<OverviewPage apiClient={apiClient} enabled={connected} />} />
            <Route path="/devices" element={<DevicesPage apiClient={apiClient} enabled={connected} />} />
            <Route path="/gallery" element={<GalleryPage apiClient={apiClient} enabled={connected} />} />
            <Route path="/gallery/:imageId" element={<PhotoViewerPage apiClient={apiClient} enabled={connected} />} />
            <Route path="/contacts" element={<ContactsPage apiClient={apiClient} enabled={connected} />} />
            <Route path="/storage" element={<StoragePage apiClient={apiClient} enabled={connected} />} />
            <Route path="*" element={<Navigate to="/overview" replace />} />
          </Routes>
        )}
      </main>
    </div>
  );
}

export function App() {
  const queryClient = useMemo(
    () =>
      new QueryClient({
        defaultOptions: {
          queries: {
            retry: false,
            staleTime: 0,
            gcTime: 5 * 60 * 1000,
            refetchOnWindowFocus: false,
          },
        },
      }),
    [],
  );

  const apiClient = useMemo(() => new ApiClient(), []);

  return (
    <QueryClientProvider client={queryClient}>
      <BrowserRouter>
        <AppShell apiClient={apiClient} />
      </BrowserRouter>
    </QueryClientProvider>
  );
}

export default App;
