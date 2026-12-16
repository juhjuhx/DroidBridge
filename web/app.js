// DropBridge management UI. All actions use real daemon APIs; no fake data.
const token = new URLSearchParams(location.hash.slice(1)).get('token') || '';
const headers = { 'X-DropBridge-Token': token, 'Content-Type': 'application/json' };
const el = (id) => document.getElementById(id);
const I18N = {
  'zh-TW': {
    send: '發送', devices: '附近裝置', guest: 'Guest', settings: '設定', history: '記錄', transfer: '傳輸',
    waiting: '等待遠端接收同意', noPeer: '請先探索或加入目標', choosePeer: '請選擇目標', rescan: '重新探索', stop: '停止分享',
    nearbyTargets: '附近可傳送的裝置', targetLost: '原目標已失效，請重新選擇。', detectedOnly: '已偵測到裝置，目前沒有可傳送的目標。',
    peersEmpty: '目前沒有已探索的裝置。', peersUnavailable: '暫時無法載入附近裝置。',
    transfersEmpty: '目前沒有傳輸工作。', consentsEmpty: '目前沒有待同意的請求。', historyEmpty: '目前沒有傳輸記錄。',
    listUnavailable: '暫時無法讀取資料。連線恢復後將重新同步。', transferProgress: '傳輸進度',
    snapshotTimeout: '讀取逾時，等待重新同步。',
    scanning: '正在重新探索…', scanDone: 'LocalSend 公告流程已完成，裝置清單會隨探索更新。',
    scanUnavailable: '這次未完成 LocalSend 公告。可以手動加入目標。', scanFailed: '探索請求失敗。',
    noFiles: '請先選擇檔案', queued: '已排入傳送', submittingTransfer: '正在提交傳送…',
    invite: '建立上傳邀請', share: '建立瀏覽器分享連結', cancel: '取消', accept: '接受', reject: '拒絕',
    systemShare: '系統分享 / AirDrop（SYSTEM_HANDOFF，結果 UNKNOWN_OUTCOME）', choose: '選擇檔案',
    theme: '主題', language: '語言', receiveDir: '接收目錄', deviceName: '裝置名稱', limits: '接收限制',
    qsStart: '啟動 Quick Share 引擎', qsStop: '停止引擎', qsOff: '此建置未包含 Quick Share feature',
  },
  en: {
    send: 'Send', devices: 'Nearby devices', guest: 'Guest', settings: 'Settings', history: 'History', transfer: 'Transfer',
    waiting: 'Waiting for remote consent', noPeer: 'Discover or add a target first', choosePeer: 'Select a target', rescan: 'Rescan', stop: 'Stop sharing',
    nearbyTargets: 'Available nearby devices', targetLost: 'Target unavailable. Select again.', detectedOnly: 'Devices detected, none ready to receive.',
    peersEmpty: 'No devices discovered yet.', peersUnavailable: 'Nearby devices could not be loaded.',
    transfersEmpty: 'There are no transfers.', consentsEmpty: 'No requests are waiting for consent.', historyEmpty: 'There is no transfer history.',
    listUnavailable: 'Could not load this list. It will update after reconnection.', transferProgress: 'Transfer progress',
    snapshotTimeout: 'Reading current state timed out. Waiting to synchronize.',
    scanning: 'Discovering devices…', scanDone: 'The LocalSend announcement cycle finished. Discovered devices will appear here.',
    scanUnavailable: 'The LocalSend announcement did not complete. You can add a target manually.', scanFailed: 'Discovery request failed.',
    noFiles: 'Choose files first', queued: 'Queued for sending', submittingTransfer: 'Submitting transfer…',
    invite: 'Create upload invitation', share: 'Create browser share link', cancel: 'Cancel', accept: 'Accept', reject: 'Reject',
    systemShare: 'System share / AirDrop (SYSTEM_HANDOFF, UNKNOWN_OUTCOME)', choose: 'Choose files',
    theme: 'Theme', language: 'Language', receiveDir: 'Receive directory', deviceName: 'Device name', limits: 'Receive limits',
    qsStart: 'Start Quick Share engine', qsStop: 'Stop engine', qsOff: 'Quick Share feature not compiled in',
  },
};
let lang = 'zh-TW';

async function api(path, options = {}) {
  const response = await fetch(path, { ...options, headers: { ...headers, ...(options.headers || {}) } });
  if (!response.ok) throw new Error(`${response.status} ${await response.text()}`);
  return response.json();
}

function node(tag, text, className) {
  const n = document.createElement(tag);
  if (text !== undefined && text !== null) n.textContent = String(text);
  if (className) n.className = className;
  return n;
}

function renderSnapshot(id, rows, emptyMessage) {
  const container = el(id);
  container.replaceChildren(...(rows.length ? rows : [node('p', t(emptyMessage), 'hint')]));
  container.removeAttribute('aria-busy');
}

function endpointLabel(p) { return `${p.key.protocol} · ${p.key.service_instance} · ${p.key.address}:${p.key.port}`; }
function capabilityLabel(p, activeQuickSharePeers) {
  if (p.status === 'BlockedPermission' || p.status === 'BlockedHardware') return 'BLOCKED';
  if (p.status === 'Unsupported') return 'UNSUPPORTED';
  // A registry observation may outlive the engine's endpoint.
  if (p.key.protocol === 'QuickShare') {
    const { service_instance, address, port } = p.key;
    const active = activeQuickSharePeers.some(peer =>
      peer.id === service_instance && peer.address === address && peer.port === port && peer.epoch === p.key.epoch);
    return active && p.status === 'ReadyToOffer' ? 'READY_TO_SEND' : 'DISCOVERED_ONLY';
  }
  if (p.key.protocol !== 'LocalSend') return 'DISCOVERED_ONLY';
  if (p.status === 'ReadyToOffer' && p.evidence === 'Resolved') return 'READY_TO_SEND';
  if (p.status === 'Resolved') return 'NEEDS_USER_ACTION';
  return 'DISCOVERED_ONLY';
}
function t(key) { return (I18N[lang] || I18N['zh-TW'])[key] || key; }

let readyPeers = [];

function renderTargets(peers, quickShare, unavailable = false) {
  const group = el('send-endpoint');
  const current = group.querySelector(':checked')?.value;
  el('target-heading').textContent = t('nearbyTargets');
  el('target-rescan').textContent = t('rescan');
  readyPeers = peers.filter(p => p.label === 'READY_TO_SEND' &&
    ['SendOnly', 'SendReceive'].includes(p.direction) && p.auth && p.auth !== 'None' &&
    p.contentKinds?.includes('File'));
  const old = new Map([...group.querySelectorAll('input')].map(input => [input.value, input]));
  for (const {key, displayName} of readyPeers) {
    const value = JSON.stringify(key);
    let input = old.get(value);
    if (!input) {
      input = node('input');
      input.type = 'radio';
      input.name = 'recipient';
      input.value = value;
      const label = node('label');
      label.append(input, node('span'));
      group.append(label);
    }
    old.delete(value);
    const name = key.protocol === 'QuickShare'
      ? quickShare.find(p => p.id === key.service_instance && p.address === key.address && p.port === key.port)?.name
      : displayName;
    const identity = key.service_instance;
    const text = input.nextElementSibling;
    const shortId = identity.length > 24 ? identity.slice(0, 12) + '…' + identity.slice(-8) : identity;
    text.replaceChildren(node('bdi', name || shortId));
    const detail = node('div', key.protocol + ' · ' + key.address + ':' + key.port, 'hint');
    if (name) detail.append(' · ', node('bdi', shortId));
    text.append(detail);
    text.title = endpointLabel({key});
  }
  for (const input of old.values()) input.parentElement.remove();
  group.removeAttribute('aria-busy');
  updateSend();
  el('target-status').textContent = unavailable ? t('peersUnavailable')
    : current && old.has(current) ? t('targetLost')
    : readyPeers.length ? '' : t(peers.length ? 'detectedOnly' : 'noPeer');
}
el('send-endpoint').addEventListener('change', () => { el('target-status').textContent = ''; updateSend(); });
let selectedSources = [];
let sourceRevision = 0;
let nativeSystemShare = false;
let sharing = false;
let settingsDirty = false;
let savedSettings = {};
let refreshing = false;
let refreshQueued = false;
let hotspotSupported = false;
let hotspotPhase = 'idle';
let hotspotBusy = false;
let hotspotRevision = 0;
async function refresh() {
  if (stopping) return;
  if (refreshing) { refreshQueued = true; return; }
  refreshing = true;
  const requestedSourceRevision = sourceRevision;
  const controller = new AbortController();
  const options = { signal: controller.signal };
  const read = path => api(path, options);
  const deadline = setTimeout(() => controller.abort(), 8000);
  try {
    const [status, peerData, consentData, transferData, jobData, settings, sourceData, qsData] = await Promise.all([
      read('/api/status'), read('/api/peers'), read('/api/consents'),
      read('/api/transfers'), read('/api/jobs'), read('/api/settings'), read('/api/sources'),
      read('/api/quickshare/status').catch(error => {
        if (controller.signal.aborted) throw error;
        return { available: false };
      }),
    ]);
    if (stopping) return;
    el('native-pick').hidden = el('folder-pick').hidden = !status.nativeFilePicker;
    nativeSystemShare = status.nativeSystemShare === true;
    el('shutdown').hidden = !status.canShutdown;
    el('status').textContent = JSON.stringify(status, null, 2);
    el('connection').textContent = 'connected';
    hotspotSupported = status.guestHotspotSupported === true;
    el('guest-hotspot').hidden = !hotspotSupported;
    if (hotspotSupported && !hotspotBusy) {
      renderHotspotPhase(status.guestHotspotState);
      if (hotspotPhase === 'active' && el('guest-hotspot').open) await syncHotspot(options);
    }
    lang = settings.language || 'zh-TW';
    document.documentElement.lang = lang;
    document.body.dataset.theme = settings.theme;
    // Never overwrite values the user is currently editing.
    if (!settingsDirty) {
      savedSettings = settings;
      const selector = el('setting-interface');
      const options = new Map([['', '自動選擇']]);
      for (const [name, ip] of status.interfaces || []) {
        if (/^\d+\./.test(ip) && !ip.startsWith('127.') && !ip.startsWith('169.254.')) {
          options.set(name, name + ' · ' + ip);
        }
      }
      if (settings.network_interface && !options.has(settings.network_interface)) {
        options.set(settings.network_interface, settings.network_interface + '（未連線）');
      }
      selector.replaceChildren(...Array.from(options, ([key, label]) => new Option(label, key)));
      selector.value = settings.network_interface || '';
      el('setting-name').value = settings.device_name;
      el('setting-receive').value = settings.receive_dir;
      el('setting-theme').value = settings.theme;
      el('setting-language').value = lang;
      el('setting-visible').value = settings.visible_seconds;
    }
    el('settings').replaceChildren(
      node('div', `版本 ${status.revision} · uptime ${status.uptimeSeconds}s`),
      node('div', `介面：${(status.interfaces || []).map(i => i.join(' ')).join(', ')}`),
      node('div', `接收目錄：${settings.receive_dir} · 接收模式：明確同意`),
      node('div', 'Adapter：' + (status.capabilities || []).filter(c => c.adapter_implemented).map(c => c.protocol).join(', ')),
    );

    // A source mutation acknowledged during this request supersedes its snapshot.
    if (requestedSourceRevision === sourceRevision) {
      const snapshot = sourceData.sources || [];
      const known = new Set(selectedSources.map(source => source.id));
      for (const source of snapshot) {
        if (!known.has(source.id)) selectedSources.push(source);
      }
      const liveIds = new Set(snapshot.map(source => source.id));
      selectedSources = selectedSources.filter(source => liveIds.has(source.id));
      renderSelected();
    } else {
      refreshQueued = true;
    }

    const qsRunning = qsData.available !== false && qsData.running === true;
    const peers = (peerData.peers || []).map(peer => ({
      ...peer, label: capabilityLabel(peer, qsRunning ? (qsData.peers || []) : []),
    }));
    renderTargets(peers, qsData.peers || []);
    const cards = peers.map(p => {
      const card = node('div', null, 'card');
      card.append(node('strong', endpointLabel(p)),
        node('div', `${p.label} · ${p.source} · ${p.transport} · ${p.auth}`));
      return card;
    });
    renderSnapshot('peers', cards, 'peersEmpty');

    el('qs-status').replaceChildren(
      node('div', qsData.available === false ? t('qsOff')
        : `engine=${qsData.state || (qsRunning ? 'running' : 'stopped')} · peers=${(qsData.peers || []).length} · activeReceives=${qsData.activeReceives || 0}`),
    );

    if (consentData.historyError) el('consent-feedback').textContent = '同意紀錄錯誤：' + consentData.historyError;
    renderSnapshot('consents', (consentData.pending || []).map(offer => {
      const card = node('div', null, 'card');
      card.append(node('strong', offer.sender), node('div', offer.files.join(', ')),
        node('div', `${offer.total_bytes} B · expires ${offer.expires_at}`, 'hint'));
      const yes = node('button', '接受');
      const no = node('button', '拒絕');
      async function decide(accept) {
        yes.disabled = no.disabled = true;
        try {
          await api(`/api/consent/${encodeURIComponent(offer.session_id)}`, {
            method: 'POST', body: JSON.stringify({ accept }),
          });
        } catch (error) {
          el('consent-feedback').textContent = error.message;
        }
        await refresh();
      }
      yes.onclick = () => decide(true);
      no.onclick = () => decide(false);
      card.append(yes, no);
      return card;
    }), 'consentsEmpty');

    renderSnapshot('transfers', (transferData.transfers || []).map(tr => {
      const card = node('div', null, 'card row');
      const progress = document.createElement('progress');
      progress.setAttribute('aria-label', t('transferProgress'));
      const knownSize = tr.size > 0 || tr.state === 'completed';
      if (knownSize) {
        progress.max = tr.size || 1;
        progress.value = tr.size ? tr.bytes : 1;
      }
      const metrics = [knownSize ? `${tr.bytes}/${tr.size} B` : `${tr.bytes} B`];
      if (Number.isFinite(tr.speedBytesPerSecond)) metrics.push(`${Math.round(tr.speedBytesPerSecond)} B/s`);
      if (tr.detail) metrics.push(tr.detail);
      card.append(node('strong', `${tr.id} · ${tr.state}`), progress,
        node('div', metrics.join(' · '), 'hint'));
      if (tr.direction === 'incoming') {
        for (const file of Object.values(tr.files)) {
          card.append(node('div', `${file.name} · ${file.state}`, 'row'));
        }
      }
      if (tr.canCancel || tr.state === 'sending' || tr.state === 'local_authorized') {
        const cancel = node('button', '取消');
        const feedback = node('div', null, 'hint');
        feedback.setAttribute('role', 'status');
        cancel.onclick = async () => {
          cancel.disabled = true;
          try {
            await api(`/api/transfer/${tr.id}/cancel`, { method: 'POST' });
            await refresh();
          } catch (error) {
            feedback.textContent = error.message;
            cancel.disabled = false;
          }
        };
        card.append(cancel, feedback);
      }
      return card;
    }), 'transfersEmpty');

    renderSnapshot('history', [...(jobData.jobs || []).map(j =>
      node('div', `${j.offer.file_name} · ${j.status} · ${j.offer.intended_destination}`, 'row')),
      ...(consentData.history || []).map(h =>
        node('div', `incoming ${h.sender} · ${h.files.join(', ')} · ${h.decision}`, 'row'))], 'historyEmpty');
  } catch (error) {
    if (stopping) return;
    renderTargets([], [], true);
    el('connection').textContent = controller.signal.aborted ? t('snapshotTimeout') : `error: ${error.message}`;
    for (const id of ['peers', 'transfers', 'consents', 'history']) {
      if (el(id).hasAttribute('aria-busy')) {
        renderSnapshot(id, [], id === 'peers' ? 'peersUnavailable' : 'listUnavailable');
      }
    }
  } finally {
    clearTimeout(deadline);
    controller.abort();
    refreshing = false;
    if (refreshQueued) { refreshQueued = false; refresh(); }
  }
}

function browserShareData() {
  if (!selectedSources.length || !navigator.share || !navigator.canShare) return null;
  const files = selectedSources.map(source => source.file);
  if (!files.every(file => file instanceof File)) return null;
  return navigator.canShare({ files }) ? { files } : null;
}

function renderSelected() {
  updateSend();
  const button = el('system-share');
  button.hidden = !nativeSystemShare && !browserShareData();
  button.disabled = sharing || !selectedSources.length;
  const share = el('share-source');
  if (share) {
    const previous = share.value;
    share.replaceChildren(...selectedSources.map(s => { const o = node('option', s.name); o.value = s.id; return o; }));
    if (selectedSources.some(s => s.id === previous)) share.value = previous;
  }
  const list = el('selected-files');
  if (!list) return;
  list.replaceChildren(...selectedSources.map(source => {
    const row = node('div', `${source.name} · ${source.size} B`, 'row');
    const remove = node('button', '移除');
    remove.onclick = async () => {
      try { const result = await api(`/api/sources/${source.id}`, { method: 'DELETE' }); if (!result.removed) { el('send-result').textContent = '檔案正在分享或傳輸中'; return; } } catch (e) { el('send-result').textContent = e.message; return; }
      sourceRevision += 1;
      selectedSources = selectedSources.filter(item => item.id !== source.id);
      renderSelected();
    };
    row.append(remove);
    return row;
  }));
}

async function stageFiles(files) {
  try {
    for (const file of files) {
      // Stream directly to the controlled shared folder; no whole-file copy in JS.
      const result = await api(`/api/stage?name=${encodeURIComponent(file.name)}`, {
        method: 'POST', body: file, headers: { ...headers, 'Content-Type': 'application/octet-stream' },
      });
      const source = { id: result.id, name: result.name, size: result.size, file };
      sourceRevision += 1;
      const existing = selectedSources.find(item => item.id === result.id);
      if (existing) Object.assign(existing, source);
      else selectedSources.push(source);
    }
  } finally {
    renderSelected();
  }
}

const tabs = [...document.querySelectorAll('[role="tab"]')];
function activateTab(selected) {
  for (const tab of tabs) {
    const active = tab === selected;
    tab.setAttribute('aria-selected', String(active));
    tab.tabIndex = active ? 0 : -1;
    el(tab.getAttribute('aria-controls')).classList.toggle('hidden', !active);
  }
}
tabs.forEach((tab, index) => {
  tab.addEventListener('click', () => activateTab(tab));
  tab.addEventListener('keydown', event => {
    let next;
    switch (event.key) {
      case 'ArrowLeft': next = (index + tabs.length - 1) % tabs.length; break;
      case 'ArrowRight': next = (index + 1) % tabs.length; break;
      case 'Home': next = 0; break;
      case 'End': next = tabs.length - 1; break;
      default: return;
    }
    event.preventDefault();
    activateTab(tabs[next]);
    tabs[next].focus();
  });
});

let submitting = false;
function selectedPeer() {
  const key = el('send-endpoint').querySelector(':checked')?.value;
  return readyPeers.find(peer => JSON.stringify(peer.key) === key);
}
function sharedFiles() {
  return el('send-advanced').open ? el('send-file').value.split(',').map(s => s.trim()).filter(Boolean) : [];
}
function updateSend() {
  const peer = selectedPeer();
  const manual = peer?.key.protocol === 'LocalSend' && sharedFiles().length;
  el('send-form').querySelector('button').disabled = submitting || !peer || !(selectedSources.length || manual);
}
el('send-file').addEventListener('input', updateSend);
el('send-advanced').addEventListener('toggle', updateSend);
el('send-form').addEventListener('submit', async event => {
  event.preventDefault();
  const button = event.currentTarget.querySelector('button[type="submit"]');
  if (button.disabled) return;
  submitting = true;
  updateSend();
  el('send-result').textContent = t('submittingTransfer');
  try {
    const peer = selectedPeer();
    if (!peer) throw new Error(t(readyPeers.length ? 'choosePeer' : 'noPeer'));
    if (peer.key.protocol === 'QuickShare') {
      const source_ids = selectedSources.map(source => source.id);
      if (!source_ids.length) throw new Error(t('noFiles'));
      const result = await api('/api/quickshare/send', {
        method: 'POST',
        body: JSON.stringify({ endpoint: peer.key.service_instance, expected_key: peer.key, source_ids }),
      });
      el('send-result').textContent = `Quick Share · ${t('queued')} · ${result.endpoint}`;
      return;
    }
    const targets = selectedSources.length
      ? selectedSources.map(s => ({ file: s.name, source_id: s.id }))
      : sharedFiles().map(file => ({ file }));
    if (!targets.length) throw new Error(t('noFiles'));
    const result = await api('/api/send/batch', {
      method: 'POST',
      body: JSON.stringify({ items: targets, endpoint: peer.key }),
    });
    el('send-result').textContent = `${targets.length} file(s): ${t('waiting')} (${result.jobs.map(j => j.id).join(', ')})`;
    refresh();
  } catch (error) { el('send-result').textContent = error.message; }
  finally { submitting = false; updateSend(); }
});

for (const [id, path] of [['native-pick', '/api/sources/pick'], ['folder-pick', '/api/sources/pick?folder=true']]) {
  const button = el(id);
  button.onclick = async () => {
    button.disabled = true;
    try { await api(path, { method: 'POST' }); await refresh(); }
    catch (error) { el('send-result').textContent = error.message; }
    finally { button.disabled = false; }
  };
}
el('stage-message').onclick = async () => {
  const input = el('message-content');
  if (!input.value.trim()) { input.focus(); return; }
  const name = /^https?:\/\/\S+$/i.test(input.value.trim()) ? '網址.txt' : '文字.txt';
  try {
    await stageFiles([new File([input.value], name, { type: 'text/plain;charset=utf-8' })]);
    input.value = '';
  } catch (error) { el('send-result').textContent = error.message; }
};
const picker = document.createElement('input');
picker.type = 'file'; picker.multiple = true; picker.style.display = 'none';
document.body.append(picker);
picker.onchange = () => stageFiles(picker.files).catch(e => { el('send-result').textContent = e.message; });
const drop = el('drop-zone');
const dropPrompt = drop.textContent;
drop.onclick = () => picker.click();
drop.ondragover = event => { event.preventDefault(); drop.textContent = '放開以暫存檔案'; };
drop.ondragleave = () => { drop.textContent = dropPrompt; };
drop.ondrop = async event => {
  event.preventDefault();
  const files = Array.from(event.dataTransfer.files);
  drop.textContent = '暫存中…';
  try {
    await stageFiles(files);
  } catch (error) {
    el('send-result').textContent = error.message;
  } finally {
    drop.textContent = dropPrompt;
  }
};

el('manual-form').addEventListener('submit', async event => {
  event.preventDefault();
  try {
    const result = await api('/api/peers/manual', {
      method: 'POST',
      body: JSON.stringify({ protocol: el('manual-proto').value, address: el('manual-ip').value, port: Number(el('manual-port').value) }),
    });
    el('manual-result').textContent = `probe OK · ${result.key.service_instance}`;
    refresh();
  } catch (error) { el('manual-result').textContent = error.message; }
});

el('system-share').onclick = async () => {
  if (sharing) return;
  const count = selectedSources.length;
  sharing = true;
  try {
    if (!count) throw new Error(t('choose'));
    el('system-share').disabled = true;
    if (nativeSystemShare) {
      el('send-result').textContent = lang === 'en' ? 'Choose a target in the system share window…' : '請在系統分享視窗選擇接收方…';
      const reply = await api('/api/system-share', {
        method: 'POST',
        body: JSON.stringify({ path: '', source_ids: selectedSources.map(s => s.id) }),
      });
      if (reply.result === 'CANCELLED') {
        el('send-result').textContent = lang === 'en' ? 'Share cancelled' : '分享已取消';
        return;
      }
      if (reply.result !== 'SYSTEM_HANDOFF') throw new Error(t('systemShare') + ' · ' + reply.result);
    } else {
      const data = browserShareData();
      if (!data) throw new Error('此瀏覽器無法分享已選的檔案');
      await navigator.share(data);
    }
    el('send-result').textContent = `${count} file(s): SYSTEM_HANDOFF / UNKNOWN_OUTCOME`;
  } catch (error) {
    el('send-result').textContent = error.name === 'AbortError' ? '分享已取消' : error.message;
  } finally {
    sharing = false;
    renderSelected();
  }
};

el('share-form').addEventListener('submit', async event => {
  event.preventDefault();
  try {
    const id = el('share-source').value;
    if (!id) throw new Error(t('choose'));
    const result = await api('/api/share', { method: 'POST', body: JSON.stringify({ path: '', source_id: id }) });
    showLink(result, el('share-result'));
  } catch (error) { el('share-result').textContent = error.message; }
});

function showLink(result, container) {
  const link = node('a', result.url); link.href = result.url; link.target = '_blank'; link.rel = 'noopener noreferrer';
  container.replaceChildren(link);
  const copy = node('button', '複製網址');
  copy.onclick = async () => { await navigator.clipboard.writeText(result.url); copy.textContent = '已複製'; };
  container.append(copy);
  if (result.qrSvg) {
    const qr = document.createElement('div');
    qr.innerHTML = result.qrSvg; // daemon-generated local SVG
    container.append(qr);
  }
}

function updateHotspotControls() {
  const phaseAllowsStart = hotspotPhase === 'idle' && !hotspotBusy;
  el('hotspot-interface').disabled = !phaseAllowsStart;
  el('hotspot-consent').disabled = !phaseAllowsStart;
  el('hotspot-start').disabled = !phaseAllowsStart ||
    !el('hotspot-interface').value || !el('hotspot-consent').checked;
  el('stop-guest').disabled = hotspotBusy || ['starting', 'stopping'].includes(hotspotPhase);
  el('create-invite').disabled = hotspotBusy || ['starting', 'stopping', 'cleanup_required'].includes(hotspotPhase);
  el('stop-guest').textContent = hotspotPhase === 'cleanup_required' ? '重試回復網路' :
    hotspotPhase === 'active' ? '停止分享與熱點' : t('stop');
}

function renderHotspotPhase(phase = 'idle') {
  const previous = hotspotPhase;
  hotspotPhase = phase;
  if (phase !== 'active') {
    el('hotspot-credentials').replaceChildren();
    if (previous === 'active') el('guest-link').replaceChildren();
  }
  const stateMessage = {
    starting: '正在啟動熱點…',
    active: '熱點已啟動。加入後開啟分享網址。',
    stopping: '正在停止分享並回復網路…',
    cleanup_required: '熱點尚未完成回復，請重試回復網路。',
  };
  if (phase !== previous || stateMessage[phase]) {
    el('hotspot-state').textContent = stateMessage[phase] || '';
  }
  updateHotspotControls();
}

function renderHotspot(data) {
  renderHotspotPhase(data.state);
  if (data.state === 'active' && data.ssid && data.password) {
    el('hotspot-credentials').replaceChildren(
      node('div', `Wi-Fi 名稱：${data.ssid}`),
      node('div', `WPA2 密碼：${data.password}`),
    );
    if (data.url) showLink(data, el('guest-link'));
  }
}

async function syncHotspot(options = {}) {
  const revision = hotspotRevision;
  try {
    const data = await api('/api/guest/hotspot', options);
    if (revision === hotspotRevision && !hotspotBusy) renderHotspot(data);
  } catch (error) {
    if (options.signal?.aborted) throw error;
    if (revision === hotspotRevision && !hotspotBusy) el('hotspot-state').textContent = error.message;
  }
}

el('guest-hotspot').addEventListener('toggle', async () => {
  if (!hotspotSupported || !el('guest-hotspot').open) return;
  const selector = el('hotspot-interface');
  const selected = selector.value;
  selector.replaceChildren(new Option('讀取 Wi-Fi 介面…', ''));
  updateHotspotControls();
  try {
    const result = await api('/api/guest/hotspot/interfaces');
    const interfaces = result.interfaces || [];
    selector.replaceChildren(new Option(interfaces.length ? '請選擇 Wi-Fi 介面' : '沒有可用的 Wi-Fi 介面', ''),
      ...interfaces.map(value => new Option(value, value)));
    selector.value = interfaces.includes(selected) ? selected : '';
  } catch (error) {
    selector.replaceChildren(new Option('無法讀取 Wi-Fi 介面', ''));
    el('hotspot-state').textContent = error.message;
  }
  updateHotspotControls();
  if (hotspotPhase !== 'idle') await syncHotspot();
});

el('hotspot-interface').onchange = updateHotspotControls;
el('hotspot-consent').onchange = updateHotspotControls;
el('hotspot-form').addEventListener('submit', async event => {
  event.preventDefault();
  if (!hotspotSupported || el('hotspot-start').disabled) return;
  const interfaceName = el('hotspot-interface').value;
  hotspotBusy = true;
  hotspotRevision += 1;
  renderHotspotPhase('starting');
  let problem;
  try {
    renderHotspot(await api('/api/guest/hotspot', {
      method: 'POST',
      body: JSON.stringify({ interface: interfaceName, allowDisruptive: true }),
    }));
  } catch (error) {
    problem = error.message;
  } finally {
    el('hotspot-consent').checked = false;
    hotspotBusy = false;
    await syncHotspot();
    if (problem) el('hotspot-state').textContent = problem;
    updateHotspotControls();
  }
});

el('create-invite').onclick = async () => {
  try { showLink(await api('/api/guest/invite', { method: 'POST' }), el('guest-link')); }
  catch (error) { el('guest-link').textContent = error.message; }
};
el('stop-guest').onclick = async () => {
  if (hotspotBusy) return;
  hotspotBusy = true;
  hotspotRevision += 1;
  if (hotspotPhase === 'active' || hotspotPhase === 'cleanup_required') renderHotspotPhase('stopping');
  updateHotspotControls();
  let message;
  try {
    const result = await api('/api/guest/stop', { method: 'POST' });
    message = result.stopped ? '已停止分享，網址已失效' : '目前沒有活動分享';
  } catch (error) {
    message = error.message;
  } finally {
    hotspotBusy = false;
    if (hotspotSupported) await syncHotspot();
    el('guest-link').textContent = message;
    updateHotspotControls();
  }
};
let lastAnnouncement = Date.now();
async function rescan(automatic = false) {
  const buttons = [el('rescan'), el('target-rescan')];
  if (stopping || buttons[0].disabled) return;
  lastAnnouncement = Date.now();
  const notices = [el('discovery-feedback'), el('target-scan-feedback')];
  for (const button of buttons) button.disabled = true;
  const show = text => {
    if (automatic === true) return;
    for (const notice of notices) {
      notice.hidden = false;
      notice.textContent = text;
    }
  };
  show(t('scanning'));
  const controller = new AbortController();
  const deadline = setTimeout(() => controller.abort(), 10000);
  try {
    const result = await api('/api/scan', { signal: controller.signal });
    show(t(result.announced ? 'scanDone' : 'scanUnavailable'));
    await refresh();
  } catch (error) {
    if (automatic === true) console.warn('Discovery refresh failed', error.message);
    else show(t('scanFailed') + ' ' + error.message);
  } finally {
    clearTimeout(deadline);
    for (const button of buttons) button.disabled = false;
  }
}
el('rescan').onclick = el('target-rescan').onclick = rescan;

el('qs-start').onclick = async () => {
  try { await api('/api/quickshare/start', { method: 'POST' }); await refresh(); }
  catch (error) { el('qs-status').textContent = error.message; }
};
el('qs-stop').onclick = async () => {
  try { await api('/api/quickshare/stop', { method: 'POST' }); await refresh(); }
  catch (error) { el('qs-status').textContent = error.message; }
};
document.querySelectorAll('#settings-form input, #settings-form select').forEach(input => {
  input.addEventListener('input', () => { settingsDirty = true; });
});

el('settings-form').addEventListener('submit', async event => {
  event.preventDefault();
  try {
    await api('/api/settings', { method: 'POST', body: JSON.stringify({
      ...savedSettings, network_interface: el('setting-interface').value,
      device_name: el('setting-name').value, receive_dir: el('setting-receive').value,
      theme: el('setting-theme').value, language: el('setting-language').value,
      visible_seconds: Number(el('setting-visible').value),
    }) });
    settingsDirty = false;
    refresh();
  } catch (error) { el('connection').textContent = error.message; }
});

let stopping = false;
el('shutdown').onclick = async () => {
  if (!confirm('結束 DropBridge？進行中的傳輸將中止。')) return;
  const button = el('shutdown');
  button.disabled = true;
  try {
    const reply = await api('/api/shutdown', { method: 'POST' });
    if (reply.stopping !== true) throw new Error('未確認結束請求');
    stopping = true;
    disconnectStream();
    el('connection').textContent = '正在結束 DropBridge…';
  } catch (error) {
    button.disabled = false;
    el('connection').textContent = error.message;
  }
};
let source;
let reconnectPoll;
function disconnectStream() {
  clearInterval(reconnectPoll);
  source?.close();
  source = null;
}
function stream() {
  if (stopping || source) return;
  source = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);
  source.onmessage = event => {
    const message = JSON.parse(event.data);
    if (['resync', 'source_staged', 'transfer_prepared', 'transfer_started', 'transfer_cancel_requested',
      'transfer_progress', 'transfer_finished', 'consent_requested', 'consent_decided', 'receiver_started',
      'scan_finished', 'mdns_peers_changed', 'localsend_peers_changed', 'peers_expired',
      'network_changed', 'network_resumed', 'guest_state_changed',
      'quickshare_state_changed', 'quickshare_started', 'quickshare_endpoint', 'quickshare_stopped'].includes(message.kind)) refresh();
  };
  source.onopen = () => { el('connection').textContent = 'connected'; refresh(); };
  source.onerror = () => { el('connection').textContent = 'reconnecting…'; };
  reconnectPoll = setInterval(() => {
    if (document.hidden) return;
    if (source && source.readyState !== EventSource.OPEN) refresh();
    // Two opportunities to renew pinned evidence within each 60s TTL.
    if (Date.now() - lastAnnouncement >= 24000) rescan(true);
  }, 5000);
}

refresh();
stream();
window.addEventListener('pagehide', disconnectStream);
window.addEventListener('pageshow', event => { if (event.persisted) stream(); });

// Android can keep the daemon alive while the foreground multicast lock
// is released. After a LocalSend observation lifetime, request one new burst.
let hiddenAt;
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    hiddenAt = Date.now();
    return;
  }
  if (hiddenAt === undefined || stopping) return;
  const elapsed = Date.now() - hiddenAt;
  hiddenAt = undefined;
  refresh();
  if (elapsed >= 24000 || Date.now() - lastAnnouncement >= 24000) rescan(true);
});
