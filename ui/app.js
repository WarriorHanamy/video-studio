(() => {
  const state = {
    health: null,
    projects: [],
    current: null,       // ClipProject
    activeVersion: 0,
    compareOn: false,
    compareVersion: 0,
    compareSplit: 0.5,
    startSec: 0,
    endSec: 0,
    loopSelection: false,
    boxMode: true,
    normBox: null,       // { x0, y0, x1, y1 }
    markers: [],         // [{ time_sec, label }]
    selectedAttIds: new Set(),
    jobs: [],
    mediaRecorder: null,
    audioChunks: [],
    speechRec: null,
  };

  const $ = (id) => document.getElementById(id);

  function fmtTime(sec) {
    const s = Math.max(0, Number(sec) || 0);
    const mins = Math.floor(s / 60);
    const rem = s - mins * 60;
    return `${String(mins).padStart(2, '0')}:${rem.toFixed(3).padStart(6, '0')}`;
  }

  function fmtSize(bytes) {
    if (!bytes) return '0 B';
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }

  function currentVerObj() {
    if (!state.current) return null;
    return (
      state.current.versions.find((v) => v.version === state.activeVersion) ||
      state.current.versions[state.current.versions.length - 1]
    );
  }

  async function apiJson(url, opts = {}) {
    const res = await fetch(url, opts);
    if (!res.ok) {
      const txt = await res.text();
      throw new Error(txt || `HTTP ${res.status}`);
    }
    return res.status === 204 ? null : res.json();
  }

  function setGlobalLight(color, text) {
    const dot = $('global-dot');
    dot.className = `led led-${color}` + (color === 'blue' || color === 'amber' ? ' pulse' : '');
    $('global-text').textContent = text;
  }

  function appendFeed(role, metaText, bodyText, extraHtml = '') {
    const feed = $('chat-feed');
    const div = document.createElement('div');
    div.className = `msg-card ${role === 'user' ? 'msg-user' : 'msg-agent'}`;
    div.innerHTML = `
      <div class="msg-head">
        <strong>${role === 'user' ? '你' : 'Video Studio'}</strong>
        <span>${metaText}</span>
      </div>
      <div class="msg-body"></div>
      ${extraHtml}
    `;
    div.querySelector('.msg-body').textContent = bodyText;
    feed.appendChild(div);
    feed.scrollTop = feed.scrollHeight;
  }

  // ---- Init & Load ----
  async function init() {
    bindEvents();
    const savedTheme = localStorage.getItem('vs_theme');
    if (savedTheme) document.documentElement.setAttribute('data-theme', savedTheme);

    state.health = await apiJson('/api/health');
    $('badge-hw').textContent = state.health.nvenc_available ? 'RTX NVENC 就绪' : 'CPU libx264';
    $('badge-engine').textContent = `${state.health.agent_backend.toUpperCase()} · ${state.health.t3_model || 'default'}`;

    await loadConfigForm();
    await refreshProjects();
    await refreshJobs();
    connectSSE();
  }

  async function refreshProjects(selectId = null) {
    const data = await apiJson('/api/projects');
    state.projects = data.projects || [];
    const sel = $('project-select');
    sel.innerHTML = '';
    if (!state.projects.length) {
      sel.innerHTML = '<option value="">（暂无视频项目）</option>';
      return;
    }
    for (const p of state.projects) {
      const opt = document.createElement('option');
      opt.value = p.id;
      opt.textContent = `${p.title} (v${p.active_version} · ${p.duration_sec.toFixed(1)}s)`;
      sel.appendChild(opt);
    }
    const target = selectId || (state.current ? state.current.id : state.projects[0].id);
    if (state.projects.some((p) => p.id === target)) {
      sel.value = target;
      await loadProject(target);
    }
  }

  async function loadProject(id, keepTime = false) {
    const prevTime = keepTime ? $('video-main').currentTime || 0 : 0;
    const proj = await apiJson(`/api/projects/${encodeURIComponent(id)}`);
    state.current = proj;
    state.activeVersion = proj.active_version;
    state.compareVersion = 0;

    const ver = currentVerObj();
    const dur = ver ? ver.metadata.duration_sec : 0;
    if (!keepTime || state.endSec <= 0 || state.endSec > dur) {
      state.startSec = 0;
      state.endSec = dur;
    }

    $('empty-stage').classList.add('hidden');
    $('player-box').classList.remove('hidden');
    $('timeline-panel').classList.remove('hidden');
    $('btn-download').classList.remove('hidden');

    renderVersionPills();
    renderVersionsTab();
    renderAttachmentStrip();
    await loadVersionMedia(state.activeVersion, prevTime);
    updateAnchorCard();
  }

  async function loadVersionMedia(version, seekTo = 0) {
    if (!state.current) return;
    state.activeVersion = version;
    const ver = currentVerObj();
    if (!ver) return;

    const pid = encodeURIComponent(state.current.id);
    const vUrl = `/api/projects/${pid}/versions/${version}/video?t=${Date.now()}`;
    const mainVid = $('video-main');
    mainVid.src = vUrl;
    mainVid.load();
    mainVid.onloadedmetadata = () => {
      const d = mainVid.duration || ver.metadata.duration_sec;
      if (state.endSec > d || state.endSec <= state.startSec) {
        state.startSec = 0;
        state.endSec = d;
      }
      mainVid.currentTime = Math.min(seekTo, Math.max(0, d - 0.05));
      updateTimelineUI();
      updateBoxOverlayUI();
    };

    $('btn-download').href = `/api/projects/${pid}/versions/${version}/video`;
    $('btn-download').download = `${state.current.title}_v${version}.mp4`;

    const m = ver.metadata;
    $('video-meta-bar').textContent =
      `v${version} · ${m.width}×${m.height} · ${m.fps.toFixed(1)}fps · ${m.duration_sec.toFixed(2)}s · ${m.codec}/${m.pix_fmt} · ${fmtSize(m.size_bytes)} · ${m.has_audio ? m.audio_codec : '无音轨'} · ${m.faststart_ok ? 'faststart ✓' : 'no-faststart'}`;

    $('filmstrip-img').src = `/api/projects/${pid}/versions/${version}/filmstrip?t=${Date.now()}`;
    try {
      const peaks = await apiJson(`/api/projects/${pid}/versions/${version}/waveform`);
      drawWaveform(peaks);
    } catch {
      drawWaveform([]);
    }

    renderVersionPills();
    syncCompareSource();
    updateAnchorCard();
  }

  function drawWaveform(peaks) {
    const canvas = $('waveform-canvas');
    const ctx = canvas.getContext('2d');
    const w = (canvas.width = canvas.clientWidth || 600);
    const h = (canvas.height = 26);
    ctx.clearRect(0, 0, w, h);
    if (!peaks || !peaks.length) return;
    ctx.fillStyle = 'rgba(56, 189, 248, 0.75)';
    const bw = w / peaks.length;
    peaks.forEach((p, i) => {
      const bh = Math.max(2, p * (h - 2));
      ctx.fillRect(i * bw, h - bh, Math.max(1, bw - 1), bh);
    });
  }

  function renderVersionPills() {
    if (!state.current) return;
    const bar = $('version-bar');
    bar.innerHTML = '';
    const cmpSel = $('compare-select');
    cmpSel.innerHTML = '';

    for (const v of state.current.versions) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = `ver-pill ${v.version === state.activeVersion ? 'active' : ''}`;
      btn.textContent = `v${v.version}`;
      btn.title = v.label;
      btn.onclick = async () => {
        await apiJson(`/api/projects/${encodeURIComponent(state.current.id)}/active`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ version: v.version }),
        });
        await loadVersionMedia(v.version, $('video-main').currentTime || 0);
      };
      bar.appendChild(btn);

      const opt = document.createElement('option');
      opt.value = String(v.version);
      opt.textContent = `A = v${v.version}`;
      cmpSel.appendChild(opt);
    }
    cmpSel.value = String(state.compareVersion);
  }

  function syncCompareSource() {
    if (!state.current) return;
    const on = state.compareOn && state.current.versions.length > 1;
    $('compare-layer').classList.toggle('hidden', !on);
    $('compare-divider').classList.toggle('hidden', !on);
    $('compare-tag-b').classList.toggle('hidden', !on);
    $('compare-select').classList.toggle('hidden', !on);
    $('btn-compare').textContent = on ? `对比 A/B：开` : `对比 A/B：关`;
    if (!on) return;

    const pid = encodeURIComponent(state.current.id);
    const cmpVid = $('video-compare');
    cmpVid.src = `/api/projects/${pid}/versions/${state.compareVersion}/video`;
    cmpVid.currentTime = $('video-main').currentTime || 0;
    $('compare-label-a').textContent = `A · v${state.compareVersion}`;
    $('compare-tag-b').textContent = `B · v${state.activeVersion}`;
    applyCompareSplit();
  }

  function applyCompareSplit() {
    const pct = Math.round(state.compareSplit * 100);
    $('compare-layer').style.clipPath = `inset(0 ${100 - pct}% 0 0)`;
    $('compare-divider').style.left = `${pct}%`;
  }

  function updateTimelineUI() {
    const ver = currentVerObj();
    const dur = Math.max(0.01, $('video-main').duration || (ver ? ver.metadata.duration_sec : 1));
    const cur = $('video-main').currentTime || 0;

    $('timecode-readout').textContent = `${fmtTime(cur)} / ${fmtTime(dur)}`;
    $('playhead-line').style.left = `${(cur / dur) * 100}%`;

    const sPct = (state.startSec / dur) * 100;
    const ePct = (state.endSec / dur) * 100;
    const band = $('selection-band');
    band.style.left = `${sPct}%`;
    band.style.width = `${Math.max(0.5, ePct - sPct)}%`;

    $('selection-readout').textContent = `选段 ${state.startSec.toFixed(2)}s → ${state.endSec.toFixed(2)}s (${(state.endSec - state.startSec).toFixed(2)}s)`;

    const ml = $('markers-layer');
    ml.innerHTML = '';
    for (const mk of state.markers) {
      const pin = document.createElement('div');
      pin.className = 'marker-pin';
      pin.style.left = `${(mk.time_sec / dur) * 100}%`;
      pin.setAttribute('data-label', mk.label);
      ml.appendChild(pin);
    }
    updateAnchorCard();
  }

  function updateBoxOverlayUI() {
    const rectEl = $('box-rect');
    const clearBtn = $('btn-clear-box');
    const ver = currentVerObj();
    if (!state.normBox || !ver) {
      rectEl.classList.add('hidden');
      clearBtn.classList.add('hidden');
      updateAnchorCard();
      return;
    }
    const { x0, y0, x1, y1 } = state.normBox;
    const l = Math.min(x0, x1);
    const t = Math.min(y0, y1);
    const w = Math.abs(x1 - x0);
    const h = Math.abs(y1 - y0);
    rectEl.style.left = `${l * 100}%`;
    rectEl.style.top = `${t * 100}%`;
    rectEl.style.width = `${w * 100}%`;
    rectEl.style.height = `${h * 100}%`;
    rectEl.classList.remove('hidden');
    clearBtn.classList.remove('hidden');

    const pxX = Math.round(l * ver.metadata.width) & ~1;
    const pxY = Math.round(t * ver.metadata.height) & ~1;
    const pxW = Math.max(16, Math.round(w * ver.metadata.width) & ~1);
    const pxH = Math.max(16, Math.round(h * ver.metadata.height) & ~1);
    $('box-coord-tag').textContent = `${pxW}×${pxH} @(${pxX},${pxY})`;
    updateAnchorCard();
  }

  function updateAnchorCard() {
    const ver = currentVerObj();
    if (!ver) {
      $('anchor-range-badge').textContent = '未加载视频';
      $('anchor-chips').innerHTML = '';
      return;
    }
    $('anchor-range-badge').textContent =
      `v${ver.version} · ${state.startSec.toFixed(2)}s → ${state.endSec.toFixed(2)}s`;

    const chips = [];
    if (state.normBox) {
      const l = Math.min(state.normBox.x0, state.normBox.x1);
      const t = Math.min(state.normBox.y0, state.normBox.y1);
      const pxW = Math.round(Math.abs(state.normBox.x1 - state.normBox.x0) * ver.metadata.width) & ~1;
      const pxH = Math.round(Math.abs(state.normBox.y1 - state.normBox.y0) * ver.metadata.height) & ~1;
      const pxX = Math.round(l * ver.metadata.width) & ~1;
      const pxY = Math.round(t * ver.metadata.height) & ~1;
      chips.push(`<span class="chip chip-blue">📐 框选 ${pxW}×${pxH}@(${pxX},${pxY})</span>`);
    } else {
      chips.push(`<span class="chip">全画幅</span>`);
    }
    if (state.markers.length) {
      chips.push(`<span class="chip chip-rust">📍 ${state.markers.length} 个标记点</span>`);
    }
    if (state.selectedAttIds.size) {
      chips.push(`<span class="chip chip-green">📎 ${state.selectedAttIds.size} 个多模态附件</span>`);
    }
    $('anchor-chips').innerHTML = chips.join('');
  }

  function renderAttachmentStrip() {
    const strip = $('attachment-strip');
    if (!state.current || !state.selectedAttIds.size) {
      strip.classList.add('hidden');
      strip.innerHTML = '';
      return;
    }
    strip.classList.remove('hidden');
    strip.innerHTML = '';
    const pid = encodeURIComponent(state.current.id);
    for (const aid of state.selectedAttIds) {
      const att = state.current.attachments.find((a) => a.id === aid);
      if (!att) continue;
      const chip = document.createElement('span');
      chip.className = 'att-chip';
      const isImg = att.kind === 'image' || att.kind === 'frame_snapshot';
      chip.innerHTML = `
        ${isImg ? `<img src="/api/projects/${pid}/attachments/${att.id}" alt="" />` : ''}
        <span>[${att.kind}] ${att.filename}</span>
        <button type="button" title="从本次提示移除">✕</button>
      `;
      chip.querySelector('button').onclick = () => {
        state.selectedAttIds.delete(aid);
        renderAttachmentStrip();
        updateAnchorCard();
      };
      strip.appendChild(chip);
    }
  }

  function buildAnchorPayload() {
    return {
      start_sec: Number(state.startSec.toFixed(3)),
      end_sec: Number(state.endSec.toFixed(3)),
      scope: $('scope-select').value,
      norm_box: state.normBox,
      playhead_sec: Number(($('video-main').currentTime || 0).toFixed(3)),
      markers: state.markers,
      attachment_ids: Array.from(state.selectedAttIds),
    };
  }

  // ---- Versions & Jobs Rendering ----
  function renderVersionsTab() {
    const list = $('versions-list');
    if (!state.current || !state.current.versions.length) {
      list.innerHTML = '<div class="empty">导入视频后显示版本历史。</div>';
      return;
    }
    list.innerHTML = '';
    const pid = encodeURIComponent(state.current.id);
    const vers = [...state.current.versions].reverse();
    for (const v of vers) {
      const card = document.createElement('div');
      card.className = 'ver-card';
      const m = v.metadata;
      card.innerHTML = `
        <div class="msg-head">
          <strong>${v.label}</strong>
          <span class="chip">${v.engine}</span>
        </div>
        <div class="meta">${m.width}×${m.height} · ${m.duration_sec.toFixed(2)}s · ${m.codec} · ${fmtSize(m.size_bytes)} ${v.elapsed_ms ? `· ${(v.elapsed_ms/1000).toFixed(1)}s` : ''}</div>
        <div class="row-tight" style="margin-top:8px">
          <button class="btn btn-sm btn-use" type="button">${v.version === state.activeVersion ? '当前版本' : '切换至此版'}</button>
          <button class="btn btn-sm btn-cmp" type="button">设为对比 A</button>
          ${v.has_script ? '<button class="btn btn-sm btn-script" type="button">看 cut.sh</button>' : ''}
          ${v.has_storyboard ? '<button class="btn btn-sm btn-sb" type="button">看接触表</button>' : ''}
        </div>
      `;
      card.querySelector('.btn-use').onclick = () => loadVersionMedia(v.version, 0);
      card.querySelector('.btn-cmp').onclick = () => {
        state.compareVersion = v.version;
        state.compareOn = true;
        syncCompareSource();
      };
      const sbBtn = card.querySelector('.btn-sb');
      if (sbBtn) {
        sbBtn.onclick = () => showInspectModal(`v${v.version} 审片接触表`, `<img src="/api/projects/${pid}/versions/${v.version}/storyboard" style="width:100%;border-radius:8px" />`);
      }
      const scBtn = card.querySelector('.btn-script');
      if (scBtn) {
        scBtn.onclick = async () => {
          const res = await fetch(`/api/projects/${pid}/versions/${v.version}/script`);
          const txt = await res.text();
          const pre = document.createElement('pre');
          pre.className = 'code-pre';
          pre.textContent = txt;
          showInspectModal(`v${v.version} 可复现脚本 (cut.sh)`, pre.outerHTML);
        };
      }
      list.appendChild(card);
    }
  }

  async function refreshJobs() {
    const data = await apiJson('/api/jobs');
    state.jobs = data.jobs || [];
    renderJobs();
  }

  function renderJobs() {
    const list = $('jobs-list');
    const running = state.jobs.filter((j) => j.status === 'running').length;
    const badge = $('jobs-badge');
    badge.textContent = String(running);
    badge.classList.toggle('hidden', running === 0);
    if (running > 0) {
      setGlobalLight('amber', `执行中 (${running})`);
    } else {
      setGlobalLight('green', '就绪');
    }

    if (!state.jobs.length) {
      list.innerHTML = '<div class="empty">暂无剪辑任务。</div>';
      return;
    }
    list.innerHTML = '';
    for (const j of state.jobs) {
      const card = document.createElement('div');
      card.className = 'job-card';
      const stepsHtml = (j.steps || [])
        .map(
          (s) => `
        <div class="step-row">
          <span class="led led-${s.light}"></span>
          <span class="meta">${s.ts}</span>
          <span><strong>${s.label}</strong> ${s.detail ? `<span class="meta">· ${s.detail}</span>` : ''}</span>
        </div>`
        )
        .join('');
      card.innerHTML = `
        <div class="msg-head">
          <span><span class="led led-${j.light} ${j.status === 'running' ? 'pulse' : ''}"></span> <strong>${j.id}</strong> · ${j.anchor_summary}</span>
          <span class="meta">${j.status}</span>
        </div>
        <div class="meta">${j.prompt}</div>
        ${stepsHtml}
      `;
      list.appendChild(card);
    }
  }

  // ---- SSE Live Events ----
  function connectSSE() {
    const es = new EventSource('/api/events');
    es.addEventListener('job_update', (ev) => {
      const job = JSON.parse(ev.data);
      const idx = state.jobs.findIndex((x) => x.id === job.id);
      if (idx >= 0) state.jobs[idx] = job;
      else state.jobs.unshift(job);
      renderJobs();
      if (job.status === 'done' && job.reply) {
        const pid = encodeURIComponent(job.project_id);
        const sbImg = `<img class="sb-preview" src="/api/projects/${pid}/versions/${job.target_version}/storyboard?t=${Date.now()}" alt="storyboard" />`;
        appendFeed('agent', `${job.id} · v${job.target_version} (${(job.elapsed_ms / 1000).toFixed(1)}s)`, job.reply, sbImg);
      } else if (job.status === 'error') {
        appendFeed('agent', `${job.id} · 失败`, job.error);
      }
    });
    es.addEventListener('version_created', async (ev) => {
      const d = JSON.parse(ev.data);
      if (state.current && d.project_id === state.current.id) {
        await loadProject(state.current.id, true);
      }
      await refreshProjects(state.current ? state.current.id : null);
    });
    es.addEventListener('jobs_changed', () => refreshJobs());
  }

  // ---- Modals & Config ----
  function showInspectModal(title, bodyHtml) {
    $('inspect-title').textContent = title;
    $('inspect-body').innerHTML = bodyHtml;
    $('inspect-modal').classList.remove('hidden');
  }

  async function openImportModal() {
    $('import-modal').classList.remove('hidden');
    try {
      const d = await apiJson('/api/local-videos');
      const sec = $('local-videos-section');
      const list = $('local-videos-list');
      if (d.files && d.files.length) {
        sec.classList.remove('hidden');
        list.innerHTML = '';
        for (const f of d.files) {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = 'btn';
          btn.textContent = `🎬 ${f.name} (${fmtSize(f.size_bytes)})`;
          btn.onclick = () => importByPath(f.path);
          list.appendChild(btn);
        }
      } else {
        sec.classList.add('hidden');
      }
    } catch {}
  }

  async function importByPath(path) {
    setGlobalLight('blue', '导入并生成胶片条…');
    try {
      const proj = await apiJson('/api/projects/import', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path }),
      });
      $('import-modal').classList.add('hidden');
      await refreshProjects(proj.id);
      setGlobalLight('green', '就绪');
    } catch (e) {
      setGlobalLight('red', '导入失败');
      alert(`导入失败: ${e.message}`);
    }
  }

  async function uploadVideoFile(file) {
    setGlobalLight('blue', `上传 ${file.name}…`);
    try {
      const fd = new FormData();
      fd.append('file', file);
      const proj = await apiJson('/api/projects/upload', { method: 'POST', body: fd });
      $('import-modal').classList.add('hidden');
      await refreshProjects(proj.id);
      setGlobalLight('green', '就绪');
    } catch (e) {
      setGlobalLight('red', '上传失败');
      alert(`上传失败: ${e.message}`);
    }
  }

  async function uploadAttachment(file, kind, note = '') {
    if (!state.current) return alert('请先导入视频项目');
    const fd = new FormData();
    fd.append('kind', kind);
    fd.append('note', note);
    fd.append('file', file);
    const rec = await apiJson(`/api/projects/${encodeURIComponent(state.current.id)}/attachments`, {
      method: 'POST',
      body: fd,
    });
    state.current.attachments.push(rec);
    state.selectedAttIds.add(rec.id);
    renderAttachmentStrip();
    updateAnchorCard();
  }

  async function loadConfigForm() {
    const cfg = await apiJson('/api/config');
    $('cfg-backend').value = cfg.agent_backend;
    $('cfg-provider').value = cfg.t3_provider;
    $('cfg-model').value = cfg.t3_model;
    $('cfg-nvenc').checked = !!cfg.prefer_nvenc;
    $('cfg-font').value = cfg.font_path || '';
    $('cfg-watch').value = (cfg.watch_dirs || []).join('\n');
  }

  // ---- Voice Recording (MediaRecorder + optional Web Speech) ----
  async function toggleVoiceRecording() {
    const btn = $('btn-voice');
    const status = $('voice-status');
    if (state.mediaRecorder && state.mediaRecorder.state === 'recording') {
      state.mediaRecorder.stop();
      if (state.speechRec) {
        try { state.speechRec.stop(); } catch {}
      }
      btn.classList.remove('btn-recording');
      btn.textContent = '🎤 语音';
      status.classList.add('hidden');
      return;
    }
    if (!state.current) return alert('请先导入视频项目');
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      state.audioChunks = [];
      const mr = new MediaRecorder(stream);
      state.mediaRecorder = mr;
      mr.ondataavailable = (e) => { if (e.data.size > 0) state.audioChunks.push(e.data); };
      mr.onstop = async () => {
        stream.getTracks().forEach((t) => t.stop());
        const blob = new Blob(state.audioChunks, { type: mr.mimeType || 'audio/webm' });
        const f = new File([blob], `voice_${Date.now()}.webm`, { type: blob.type });
        await uploadAttachment(f, 'voice_note', '用户麦克风录制的语音指令或选段配音素材');
      };
      mr.start();

      // Optional live browser Speech-to-Text into prompt textarea
      const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
      if (SR) {
        const sr = new SR();
        sr.lang = 'zh-CN';
        sr.continuous = true;
        sr.interimResults = false;
        sr.onresult = (e) => {
          const text = Array.from(e.results).map((r) => r[0].transcript).join('');
          const inp = $('prompt-input');
          inp.value = (inp.value ? inp.value + ' ' : '') + text;
        };
        try { sr.start(); state.speechRec = sr; } catch {}
      }

      btn.classList.add('btn-recording');
      btn.textContent = '⏹ 停止录音';
      status.classList.remove('hidden');
    } catch (err) {
      alert(`无法开启麦克风: ${err.message}`);
    }
  }

  // ---- Bind All UI Interactions ----
  function bindEvents() {
    $('btn-theme').onclick = () => {
      const cur = document.documentElement.getAttribute('data-theme') || 'dark';
      const next = cur === 'dark' ? 'light' : 'dark';
      document.documentElement.setAttribute('data-theme', next);
      localStorage.setItem('vs_theme', next);
    };

    $('project-select').onchange = (e) => {
      if (e.target.value) loadProject(e.target.value);
    };

    $('btn-open-import').onclick = openImportModal;
    $('btn-empty-import').onclick = openImportModal;
    $('btn-close-modal').onclick = () => $('import-modal').classList.add('hidden');
    $('modal-backdrop').onclick = () => $('import-modal').classList.add('hidden');
    $('btn-close-inspect').onclick = () => $('inspect-modal').classList.add('hidden');
    $('inspect-backdrop').onclick = () => $('inspect-modal').classList.add('hidden');

    const dz = $('dropzone-video');
    dz.onclick = () => $('inp-upload-video').click();
    dz.ondragover = (e) => { e.preventDefault(); dz.classList.add('dragover'); };
    dz.ondragleave = () => dz.classList.remove('dragover');
    dz.ondrop = (e) => {
      e.preventDefault();
      dz.classList.remove('dragover');
      if (e.dataTransfer.files[0]) uploadVideoFile(e.dataTransfer.files[0]);
    };
    $('inp-upload-video').onchange = (e) => {
      if (e.target.files[0]) uploadVideoFile(e.target.files[0]);
      e.target.value = '';
    };
    $('import-path-form').onsubmit = (e) => {
      e.preventDefault();
      const p = $('inp-import-path').value.trim();
      if (p) importByPath(p);
    };

    // Tabs
    const tabs = [
      ['tab-edit', 'panel-edit'],
      ['tab-jobs', 'panel-jobs'],
      ['tab-versions', 'panel-versions'],
      ['tab-cfg', 'panel-cfg'],
    ];
    tabs.forEach(([tid, pid]) => {
      $(tid).onclick = () => {
        tabs.forEach(([t, p]) => {
          $(t).classList.toggle('active', t === tid);
          $(p).classList.toggle('active', p === pid);
        });
      };
    });

    // Video playback & transport
    const vid = $('video-main');
    const cmpVid = $('video-compare');
    vid.addEventListener('timeupdate', () => {
      if (state.loopSelection && vid.currentTime >= state.endSec) {
        vid.currentTime = state.startSec;
      }
      if (state.compareOn && Math.abs(cmpVid.currentTime - vid.currentTime) > 0.12) {
        cmpVid.currentTime = vid.currentTime;
      }
      updateTimelineUI();
    });
    vid.addEventListener('play', () => {
      $('btn-play').textContent = '⏸';
      if (state.compareOn) cmpVid.play().catch(() => {});
    });
    vid.addEventListener('pause', () => {
      $('btn-play').textContent = '▶';
      if (state.compareOn) cmpVid.pause();
    });

    $('btn-play').onclick = () => (vid.paused ? vid.play() : vid.pause());
    const step = (delta) => {
      vid.pause();
      vid.currentTime = Math.max(0, Math.min(vid.duration || 0, (vid.currentTime || 0) + delta));
      updateTimelineUI();
    };
    $('btn-step-back-big').onclick = () => step(-0.5);
    $('btn-step-fwd-big').onclick = () => step(0.5);
    $('btn-step-back-frame').onclick = () => {
      const fps = currentVerObj()?.metadata?.fps || 25;
      step(-1 / fps);
    };
    $('btn-step-fwd-frame').onclick = () => {
      const fps = currentVerObj()?.metadata?.fps || 25;
      step(1 / fps);
    };

    $('btn-set-in').onclick = () => {
      state.startSec = vid.currentTime || 0;
      if (state.endSec < state.startSec) state.endSec = vid.duration || state.startSec;
      updateTimelineUI();
    };
    $('btn-set-out').onclick = () => {
      state.endSec = vid.currentTime || 0;
      if (state.startSec > state.endSec) state.startSec = 0;
      updateTimelineUI();
    };
    $('btn-loop-sel').onclick = () => {
      state.loopSelection = !state.loopSelection;
      $('btn-loop-sel').classList.toggle('btn-anchor', state.loopSelection);
      $('btn-loop-sel').classList.toggle('active', state.loopSelection);
      if (state.loopSelection) {
        vid.currentTime = state.startSec;
        vid.play();
      }
    };
    $('btn-add-marker').onclick = () => {
      const t = Number((vid.currentTime || 0).toFixed(3));
      const label = prompt(`为 ${fmtTime(t)} 添加标记说明：`, `重点 #${state.markers.length + 1}`);
      if (label && label.trim()) {
        state.markers.push({ time_sec: t, label: label.trim() });
        updateTimelineUI();
      }
    };

    // Timeline scrub & drag handles
    const track = $('timeline-track');
    let dragKind = null; // 'scrub' | 'in' | 'out'
    const timeFromClientX = (clientX) => {
      const r = track.getBoundingClientRect();
      const frac = Math.max(0, Math.min(1, (clientX - r.left) / r.width));
      return frac * (vid.duration || currentVerObj()?.metadata?.duration_sec || 1);
    };
    $('handle-in').onpointerdown = (e) => { e.stopPropagation(); dragKind = 'in'; track.setPointerCapture(e.pointerId); };
    $('handle-out').onpointerdown = (e) => { e.stopPropagation(); dragKind = 'out'; track.setPointerCapture(e.pointerId); };
    track.onpointerdown = (e) => {
      dragKind = 'scrub';
      track.setPointerCapture(e.pointerId);
      vid.currentTime = timeFromClientX(e.clientX);
      updateTimelineUI();
    };
    track.onpointermove = (e) => {
      if (!dragKind) return;
      const t = timeFromClientX(e.clientX);
      if (dragKind === 'scrub') {
        vid.currentTime = t;
      } else if (dragKind === 'in') {
        state.startSec = Math.min(t, Math.max(0, state.endSec - 0.1));
        vid.currentTime = state.startSec;
      } else if (dragKind === 'out') {
        state.endSec = Math.max(t, state.startSec + 0.1);
        vid.currentTime = state.endSec;
      }
      updateTimelineUI();
    };
    track.onpointerup = () => { dragKind = null; };

    // A/B Compare toggle & wipe drag
    $('btn-compare').onclick = () => {
      state.compareOn = !state.compareOn;
      syncCompareSource();
    };
    $('compare-select').onchange = (e) => {
      state.compareVersion = Number(e.target.value);
      syncCompareSource();
    };
    const cmpDiv = $('compare-divider');
    let draggingCmp = false;
    cmpDiv.onpointerdown = (e) => { draggingCmp = true; cmpDiv.setPointerCapture(e.pointerId); e.stopPropagation(); };
    cmpDiv.onpointermove = (e) => {
      if (!draggingCmp) return;
      const r = $('media-frame').getBoundingClientRect();
      state.compareSplit = Math.max(0.05, Math.min(0.95, (e.clientX - r.left) / r.width));
      applyCompareSplit();
    };
    cmpDiv.onpointerup = () => { draggingCmp = false; };

    // Spatial NormBox drawing on video canvas
    const overlay = $('box-overlay');
    overlay.classList.add('drawing-enabled');
    let drawingBox = false;
    let startPt = null;
    $('btn-box-mode').onclick = () => {
      state.boxMode = !state.boxMode;
      $('btn-box-mode').classList.toggle('active', state.boxMode);
      $('btn-box-mode').textContent = state.boxMode ? '📐 画面框选：开' : '📐 画面框选：关';
      overlay.classList.toggle('drawing-enabled', state.boxMode);
    };
    $('btn-clear-box').onclick = () => {
      state.normBox = null;
      updateBoxOverlayUI();
    };
    overlay.onpointerdown = (e) => {
      if (!state.boxMode) return;
      const r = overlay.getBoundingClientRect();
      startPt = {
        x: Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)),
        y: Math.max(0, Math.min(1, (e.clientY - r.top) / r.height)),
      };
      drawingBox = true;
      overlay.setPointerCapture(e.pointerId);
    };
    overlay.onpointermove = (e) => {
      if (!drawingBox || !startPt) return;
      const r = overlay.getBoundingClientRect();
      const x1 = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width));
      const y1 = Math.max(0, Math.min(1, (e.clientY - r.top) / r.height));
      state.normBox = { x0: startPt.x, y0: startPt.y, x1, y1 };
      updateBoxOverlayUI();
    };
    overlay.onpointerup = () => {
      if (!drawingBox) return;
      drawingBox = false;
      if (state.normBox && (Math.abs(state.normBox.x1 - state.normBox.x0) < 0.02 || Math.abs(state.normBox.y1 - state.normBox.y0) < 0.02)) {
        state.normBox = null;
        updateBoxOverlayUI();
      }
    };

    // Capture current frame as multimodal PNG reference
    $('btn-snap-frame').onclick = async () => {
      if (!state.current) return;
      const t = vid.currentTime || 0;
      const rec = await apiJson(`/api/projects/${encodeURIComponent(state.current.id)}/capture-frame`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ version: state.activeVersion, time_sec: t }),
      });
      state.current.attachments.push(rec);
      state.selectedAttIds.add(rec.id);
      renderAttachmentStrip();
      updateAnchorCard();
    };

    // Multimodal file inputs & voice
    $('inp-att-image').onchange = (e) => { if (e.target.files[0]) uploadAttachment(e.target.files[0], 'image'); e.target.value = ''; };
    $('inp-att-audio').onchange = (e) => { if (e.target.files[0]) uploadAttachment(e.target.files[0], 'audio'); e.target.value = ''; };
    $('inp-att-media').onchange = (e) => {
      const f = e.target.files[0];
      if (!f) return;
      const kind = /\.(srt|ass|vtt)$/i.test(f.name) ? 'subtitle' : 'video';
      uploadAttachment(f, kind);
      e.target.value = '';
    };
    $('btn-voice').onclick = toggleVoiceRecording;

    // Preset chips
    document.querySelectorAll('.preset-chip').forEach((btn) => {
      btn.onclick = () => {
        $('prompt-input').value = btn.dataset.prompt;
        $('prompt-input').focus();
      };
    });

    // L1 Quick deterministic FFmpeg buttons
    document.querySelectorAll('[data-quick]').forEach((btn) => {
      btn.onclick = async () => {
        if (!state.current) return;
        const op = btn.dataset.quick;
        const speed = btn.dataset.speed ? Number(btn.dataset.speed) : undefined;
        setGlobalLight('blue', `L1 FFmpeg 执行中…`);
        try {
          const res = await apiJson('/api/quick-op', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              project_id: state.current.id,
              base_version: state.activeVersion,
              op,
              speed,
              anchor: buildAnchorPayload(),
            }),
          });
          appendFeed('agent', `L1 秒级 FFmpeg · v${res.version.version}`, `已完成：${res.version.label}（耗时 ${(res.version.elapsed_ms / 1000).toFixed(2)}s，0 Token）`);
          setGlobalLight('green', '就绪');
        } catch (err) {
          setGlobalLight('red', 'L1 失败');
          appendFeed('agent', 'L1 失败', err.message);
        }
      };
    });

    // L2 Agentic Edit Submit
    $('edit-form').onsubmit = async (e) => {
      e.preventDefault();
      if (!state.current) return alert('请先导入视频');
      const prompt = $('prompt-input').value.trim();
      if (!prompt) return;
      const anchor = buildAnchorPayload();
      appendFeed('user', `v${state.activeVersion} · ${anchor.start_sec.toFixed(2)}s–${anchor.end_sec.toFixed(2)}s`, prompt);
      $('prompt-input').value = '';
      try {
        await apiJson('/api/agent-edit', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            project_id: state.current.id,
            base_version: state.activeVersion,
            prompt,
            anchor,
          }),
        });
      } catch (err) {
        appendFeed('agent', '派发失败', err.message);
      }
    };

    $('prompt-input').addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        $('edit-form').requestSubmit();
      }
    });

    // Keyboard shortcuts when not typing
    window.addEventListener('keydown', (e) => {
      if (['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement.tagName)) return;
      if (e.code === 'Space') { e.preventDefault(); $('btn-play').click(); }
      else if (e.key === 'i' || e.key === 'I') { $('btn-set-in').click(); }
      else if (e.key === 'o' || e.key === 'O') { $('btn-set-out').click(); }
      else if (e.key === 'm' || e.key === 'M') { $('btn-add-marker').click(); }
    });

    $('btn-clear-jobs').onclick = () => apiJson('/api/jobs/clear', { method: 'POST' });

    $('cfg-form').onsubmit = async (e) => {
      e.preventDefault();
      const watchDirs = $('cfg-watch').value.split('\n').map((s) => s.trim()).filter(Boolean);
      const updated = await apiJson('/api/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          agent_backend: $('cfg-backend').value,
          t3_provider: $('cfg-provider').value,
          t3_model: $('cfg-model').value,
          prefer_nvenc: $('cfg-nvenc').checked,
          font_path: $('cfg-font').value,
          watch_dirs: watchDirs,
        }),
      });
      $('badge-engine').textContent = `${updated.agent_backend.toUpperCase()} · ${updated.t3_model}`;
      $('cfg-saved').classList.remove('hidden');
      setTimeout(() => $('cfg-saved').classList.add('hidden'), 1800);
    };
  }

  init().catch((err) => console.error('Video Studio init error:', err));
})();
