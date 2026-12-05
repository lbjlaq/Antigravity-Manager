import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';

const products = { cli: 'Antigravity CLI', desktop: 'Antigravity', ide: 'Antigravity IDE' };
type Product = keyof typeof products;

function Installer({ product, zh }: { product: Product; zh: boolean }) {
  const [installed, setInstalled] = useState<string | null>();
  const [versions, setVersions] = useState<string[]>([]);
  const [selected, select] = useState('');
  const [checking, check] = useState(0);
  const [busy, setBusy] = useState(true);
  const [message, setMessage] = useState('');
  useEffect(() => {
    let current = true;
    setBusy(true);
    setMessage('');
    const localVersion = invoke<string | null>('installed_product_version', { product }).then(local => {
      if (current) setInstalled(local);
    });
    const catalog = invoke<string[]>('product_versions', { product }).then(list => {
      if (!current) return;
      setVersions(list);
      select(previous => list.includes(previous) ? previous : list[0] || '');
    });
    Promise.allSettled([localVersion, catalog]).then(results => {
      if (!current) return;
      setMessage(results.flatMap(r => r.status === 'rejected' ? [String(r.reason)] : []).join(' · '));
      setBusy(false);
    });
    return () => { current = false; };
  }, [product, checking]);
  const install = async () => {
    setBusy(true);
    setMessage('');
    try {
      await invoke('install_product_version', { product, version: selected });
      check(n => n + 1);
    } catch (e) {
      setMessage(String(e));
      setBusy(false);
    }
  };
  const latest = versions[0];
  const update = installed && latest && latest.localeCompare(installed, 'en', { numeric: true }) > 0;
  return <article className="flex flex-col gap-2 rounded-xl border border-slate-200 p-4 dark:border-zinc-700">
    <h3 className="font-semibold">{products[product]}</h3>
    <p className="text-sm">{installed === undefined ? '—' : installed || (zh ? '未检测到安装' : 'Installation not detected')}
      {update && <span> · {zh ? '可更新至' : 'Update available'} {latest}</span>}</p>
    <select aria-label={products[product] + (zh ? ' 目标版本' : ' target version')} disabled={busy || !versions.length}
      className="rounded border bg-transparent p-1" value={selected} onChange={e => select(e.target.value)}>
      {versions.map(v => <option key={v} value={v}>{v}</option>)}
    </select>
    <div className="flex gap-3 text-sm">
      <button disabled={busy || !selected} onClick={install}>{zh ? '安装所选版本' : 'Install selected version'}</button>
      <button disabled={busy} onClick={() => check(n => n + 1)}>{zh ? '检查更新' : 'Check for updates'}</button>
    </div>
    <span role="status" className="break-words text-xs">{busy ? (zh ? '处理中…' : 'Working…') : message}</span>
  </article>;
}

export function ProductInstallers({ lang }: { lang: string }) {
  return <section className="col-span-full grid gap-3 md:grid-cols-3">
    {(Object.keys(products) as Product[]).map(product => <Installer key={product} product={product} zh={lang.startsWith('zh')} />)}
  </section>;
}
