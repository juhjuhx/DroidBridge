// Guest tokens remain scoped to this invitation's URL.
const base = location.pathname.replace(/\/$/, '');
const panel = document.getElementById('panel');
const result = document.getElementById('result');
const tus = { 'Tus-Resumable': '1.0.0' };

document.getElementById('copy').onclick = async () => {
  try {
    await navigator.clipboard.writeText(location.href);
    result.textContent = '已複製連結';
  } catch { result.textContent = location.href; }
};

if (panel.dataset.mode === 'upload') {
  const input = document.createElement('input');
  input.type = 'file';
  input.multiple = true;
  const send = document.createElement('button');
  send.textContent = '上傳';
  const cancel = document.createElement('button');
  cancel.textContent = '取消 / Cancel';
  cancel.disabled = true;
  const progress = document.createElement('progress');
  progress.max = 100;
  progress.value = 0;
  panel.append(input, send, cancel, progress);

  // Retry only against the same selected File object, never another file of equal size.
  const pending = new WeakMap();
  const completed = new WeakSet();
  let controller;
  cancel.onclick = () => controller?.abort();

  async function upload(file, signal) {
    let path = pending.get(file);
    let offset = 0;
    if (path) {
      const head = await fetch(path, { method: 'HEAD', headers: tus, signal });
      if (!head.ok) throw Error('續傳工作已結束或過期。請先確認接收結果，再重新選檔。');
      offset = Number(head.headers.get('Upload-Offset'));
      if (!Number.isSafeInteger(offset) || offset < 0 || offset > file.size) throw Error('接收端回報無效的續傳位置');
    } else {
      const encodedName = btoa(Array.from(new TextEncoder().encode(file.name), b => String.fromCharCode(b)).join(''));
      const created = await fetch(base + '/uploads', {
        method: 'POST',
        headers: { ...tus, 'Upload-Length': String(file.size), 'Upload-Metadata': 'filename ' + encodedName },
        signal,
      });
      if (!created.ok) throw Error('建立上傳失敗 ' + created.status);
      path = created.headers.get('Location');
      if (!path || !path.startsWith(base + '/uploads/')) throw Error('接收端未提供有效的續傳位置');
      pending.set(file, path);
    }
    while (offset < file.size) {
      const end = Math.min(file.size, offset + 4 * 1024 * 1024);
      const patch = await fetch(path, {
        method: 'PATCH',
        headers: { ...tus, 'Content-Type': 'application/offset+octet-stream', 'Upload-Offset': String(offset) },
        body: file.slice(offset, end), signal,
      });
      if (patch.status !== 204 || patch.headers.get('Upload-Offset') !== String(end)) {
        throw Error('傳輸中斷，請按上傳重試（HTTP ' + patch.status + '）');
      }
      offset = end;
      progress.value = Math.round(100 * end / file.size);
    }
    pending.delete(file);
    completed.add(file);
    progress.value = 100;
  }

  send.onclick = async () => {
    if (!input.files.length) { result.textContent = '請選擇檔案'; return; }
    input.disabled = send.disabled = true;
    cancel.disabled = false;
    controller = new AbortController();
    let current;
    try {
      for (current of input.files) {
        if (completed.has(current)) continue;
        result.textContent = current.name;
        progress.value = 0;
        await upload(current, controller.signal);
      }
      result.textContent = '已完成 ' + input.files.length + ' 個檔案';
    } catch (error) {
      if (controller.signal.aborted) {
        const path = pending.get(current);
        if (path) {
          try {
            const response = await fetch(path, { method: 'DELETE', headers: tus });
            result.textContent = response.status === 204 ? '已取消' : '取消結果待確認，請檢查接收端';
            if (response.ok || response.status === 410) pending.delete(current);
          } catch { result.textContent = '無法確認取消結果，請檢查接收端'; }
        } else { result.textContent = '已停止上傳'; }
      } else { result.textContent = String(error.message || error); }
    } finally {
      input.disabled = send.disabled = false;
      cancel.disabled = true;
      controller = undefined;
    }
  };
}
