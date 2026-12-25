import type { ModAPI } from '@oh-my-diff/mod-api';

export default function activate(api: ModAPI) {
  const watch = () => {
    api.host.call('workspace.watch', { key: 'src', paths: ['src'], recursive: true, debounce_ms: 250 });
  };
  api.on('start', watch);
  api.on('resume', watch);
  api.on('workspace_change', change => {
    if (change.source !== 'external') return;
    const [first] = change.changes;
    api.host.tryCall('terminal.notify', { title: 'Files changed outside Codex', body: first ? `${change.changes.length} change(s), first: ${first.path}` : 'Too many changes to list' });
  });
}
