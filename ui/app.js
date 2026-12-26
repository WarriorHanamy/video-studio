(() => {
  const state = {
    health: null,
    projects: [],
    current: null,        // Persistent ProductionProject
    activeVersion: 0,
    compareOn: false,
    compareVersion: 0,
    compareSplit: 0.5,
    safeGuides: false,
    boxMode: true,
    startSec: 0,
    endSec: 0,
    loopSelection: false,
    normBox: null,
    markers: [],
    pinnedAssetIds: new Set(),
    pinnedCtxIds: new Set(),
    jobs: [],
    mediaRecorder: null,
    audioChunks: [],
    speechRec: null,
    saveTimer: null,
    mediaLoadSeq: 0,
    livePreviewActive: false,
    liveRenderDetail: '',
    liveTickTimer: null,
    finalFlashTimer: null,
    renderedMsgKey: '',
    feedPinnedBottom: true,
  };

  const $ = (id) => document.getElementById(id);

  function fmtTime(sec) {
    const s = Math.max(0, Number(sec) || 0);
    const m = Math.floor(s / 60);
    const r = s - m * 60;
    return `${String(m).padStart(2, '0')}:${r.toFixed(3).padStart(6, '0')}`;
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

  async function api(url, opts = {}) {
    const res = await fetch(url, opts);
    if (!res.ok) {
      const txt = await res.text();
      throw new Error(txt || `HTTP ${res.status}`);
    }
    return res.status === 204 ? null : res.json();
  }

  function setGlobalStatus(dotCls, text) {
    $('global-dot').className = `dot dot-${dotCls}` + (dotCls === 'blue' || dotCls === 'amber' ? ' pulse' : '');
    $('global-text').textContent = text;
  }

  function schedulePersistTimeline() {
    if (!state.current) return;
    clearTimeout(state.saveTimer);
    state.saveTimer = setTimeout(() => {
      api(`/api/projects/${encodeURIComponent(state.current.id)}/timeline`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          markers: state.markers,
          last_selection: buildAnchorPayload(),
        }),
      }).catch(() => {});
    }, 500);
  }

  // ---- Init ----
  async function init() {
    bindEvents();
    state.health = await api('/api/health');
    $('badge-hw').textContent = state.health.nvenc_available ? 'NVENC · GPU' : 'CPU libx264';
    $('badge-model').textContent = `${state.health.model} · ${state.health.reasoning_effort}`;
    $('effort-select').value = state.health.reasoning_effort === 'xhigh' ? 'xhigh' : 'high';

    await loadConfigForm();
    await refreshProjects();
    await refreshJobs();
    connectSSE();
  }

  async function refreshProjectDropdown(selectId = null) {
    const d = await api('/api/projects');
    state.projects = d.projects || [];
    const sel = $('project-select');
    sel.innerHTML = '';
    if (!state.projects.length) {
      sel.innerHTML = '<option value="">（点击右侧新建持久化视频工程）</option>';
      return null;
    }
    for (const p of state.projects) {
      const opt = document.createElement('option');
      opt.value = p.id;
      opt.textContent = `${p.title} · v${p.active_version} (${p.asset_count}素材 / ${p.context_count}工程)`;
      sel.appendChild(opt);
    }
    const target = selectId || (state.current ? state.current.id : state.projects[0].id);
    if (state.projects.some((p) => p.id === target)) {
      sel.value = target;
      return target;
    }
    return null;
  }

  async function refreshProjects(selectId = null) {
    const target = await refreshProjectDropdown(selectId);
    if (target) {
      await loadProject(target);
    }
  }

  async function loadProject(id, opts = {}) {
    // Support boolean second arg for backwards compatibility
    if (typeof opts === 'boolean') opts = { keepPlayhead: opts };
    const keepPlayhead = !!opts.keepPlayhead;
    const skipMedia = !!opts.skipMedia;
    const flashFinalVer = opts.flashFinal ?? null;

    const prevTime = keepPlayhead ? $('video-main').currentTime || 0 : 0;
    const proj = await api(`/api/projects/${encodeURIComponent(id)}`);
    state.current = proj;
    state.activeVersion = proj.active_version;
    state.markers = proj.markers || [];

    const ver = currentVerObj();
    const dur = ver ? ver.metadata.duration_sec : 0;

    if (!keepPlayhead && proj.last_selection) {
      state.startSec = Math.min(proj.last_selection.start_sec || 0, dur);
      state.endSec = Math.min(proj.last_selection.end_sec || dur, dur);
      if (state.endSec <= state.startSec) { state.startSec = 0; state.endSec = dur; }
      state.normBox = proj.last_selection.norm_box || null;
      $('scope-select').value = proj.last_selection.scope || 'splice_selected';
    } else if (!keepPlayhead || state.endSec > dur || state.endSec <= state.startSec) {
      state.startSec = 0;
      state.endSec = dur;
    }

    $('empty-stage').classList.add('hidden');
    $('player-stage').classList.remove('hidden');
    $('transport-deck').classList.remove('hidden');
    $('nle-timeline').classList.remove('hidden');
    $('btn-download').classList.remove('hidden');

    renderMediaBin();
    renderContextProjects();
    renderP0Panel();
    renderCutsTab();
    renderDirectorFeed(!keepPlayhead);
    renderPinnedStrip();
    updateCodeTruthBadge();
    await loadCodeFiles();
    if (!skipMedia) {
      await loadVersionMedia(
        state.activeVersion,
        keepPlayhead ? prevTime : (proj.last_selection?.playhead_sec || 0),
        flashFinalVer
      );
    }
  }

  function updateCodeTruthBadge() {
    const b = $('badge-code');
    if (!state.current) {
      b.textContent = 'Code-as-Truth';
      b.className = 'nle-tag';
      return;
    }
    const recovering = state.jobs.some(
      (j) => j.status === 'running' && j.kind === 'recover_code' && j.project_id === state.current.id
    );
    if (recovering) {
      b.textContent = '🧬 自动建模 Code 中…';
      b.className = 'nle-tag tag-code-busy';
    } else if (state.current.code_ready) {
      b.textContent = '</> Code-as-Truth ✓';
      b.className = 'nle-tag tag-code-ok';
    } else {
      b.textContent = '等待自动建模 Code';
      b.className = 'nle-tag';
    }
  }

  async function loadCodeFiles() {
    if (!state.current) return;
    const pid = encodeURIComponent(state.current.id);
    const d = await api(`/api/projects/${pid}/code`);
    const sel = $('code-file-select');
    const prev = sel.value;
    sel.innerHTML = '';
    const files = d.files || [];
    if (!files.length) {
      sel.innerHTML = '<option value="">（Astra 自动建模中…）</option>';
      $('code-viewer').textContent = '';
      $('code-status-hint').textContent = '导入 MP4 后 Astra 已自动在后台逆向生成 scene.json + pipeline.py，无需任何手动操作。';
      return;
    }
    for (const f of files) {
      const opt = document.createElement('option');
      opt.value = f;
      opt.textContent = `code/${f}`;
      sel.appendChild(opt);
    }
    const target = files.includes(prev) ? prev : (files.includes('scene.json') ? 'scene.json' : files[0]);
    sel.value = target;
    $('code-status-hint').textContent = '只读真相代码视图 · 实时监控 code/ 变更并毫秒级自动热渲染（全权由 Astra 维护）。';
    await openCodeFile(target);
  }

  function escapeHtml(s) {
    return String(s || '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
  }

  function highlightCode(relPath, raw) {
    const esc = escapeHtml(raw);
    if (relPath.endsWith('.json')) {
      return esc.replace(
        /(&quot;|")(\\.|[^"\\])*\1(\s*:)?|\b(true|false|null)\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g,
        (m, _q, _g, isKey, kw) => {
          if (isKey) return `<span class="tok-key">${m.slice(0, -isKey.length)}</span>${isKey}`;
          if (kw) return `<span class="tok-bool">${m}</span>`;
          if (m.startsWith('"')) return `<span class="tok-str">${m}</span>`;
          return `<span class="tok-num">${m}</span>`;
        }
      );
    }
    return esc
      .replace(/(#[^\n]*)/g, '<span class="tok-cmt">$1</span>')
      .replace(
        /\b(def|class|import|from|return|if|elif|else|for|in|while|with|as|try|except|raise|True|False|None)\b/g,
        '<span class="tok-kw">$1</span>'
      );
  }

  function renderSafeMarkdown(raw) {
    const lines = String(raw || '').split('\n');
    const out = [];
    let inList = false;
    const inline = (line) =>
      escapeHtml(line)
        .replace(/\[([^\]]+)\]\(([^)]+)\)/g, '<span class="md-badge">$1</span>')
        .replace(/`([^`]+)`/g, '<code class="md-code">$1</code>')
        .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');

    for (const rawLine of lines) {
      const line = rawLine.trim();
      if (!line) {
        if (inList) { out.push('</ul>'); inList = false; }
        continue;
      }
      if (line.startsWith('- ') || line.startsWith('* ')) {
        if (!inList) { out.push('<ul>'); inList = true; }
        out.push(`<li>${inline(line.slice(2))}</li>`);
      } else if (line.startsWith('### ') || line.startsWith('## ')) {
        if (inList) { out.push('</ul>'); inList = false; }
        out.push(`<p><strong>${inline(line.replace(/^#+\s*/, ''))}</strong></p>`);
      } else if (line.startsWith('|')) {
        continue; // Keep chat cards scannable (skip raw markdown table borders)
      } else {
        if (inList) { out.push('</ul>'); inList = false; }
        out.push(`<p>${inline(line)}</p>`);
      }
    }
    if (inList) out.push('</ul>');
    return out.join('');
  }

  async function openCodeFile(relPath) {
    if (!state.current || !relPath) return;
    const pid = encodeURIComponent(state.current.id);
    const d = await api(`/api/projects/${pid}/code/file?path=${encodeURIComponent(relPath)}`);
    $('code-viewer').innerHTML = highlightCode(relPath, d.content || '');
  }

  function swapVideoSource(url, seekTo, seq, onReady) {
    const vid = $('video-main');
    const wasPlaying = !vid.paused && !vid.ended;
    vid.preload = 'auto';
    vid.onloadedmetadata = () => {
      if (seq !== state.mediaLoadSeq) return;
      const d = Number.isFinite(vid.duration) && vid.duration > 0 ? vid.duration : 0;
      const target = d > 0 ? Math.min(Math.max(0, seekTo), Math.max(0, d - 0.05)) : 0;
      // Nudge 0.001s when seeking to 0 so WebKitGTK/Chromium guarantees a fresh GPU frame repaint
      vid.currentTime = target === 0 && d > 0.1 ? 0.001 : target;
      if (onReady) onReady(d);
      if (wasPlaying) vid.play().catch(() => {});
    };
    vid.src = url;
    vid.load();
  }

  function showMonitorBadge(text, isFinal = false, autoHideMs = 0) {
    const el = $('live-preview-badge');
    clearTimeout(state.finalFlashTimer);
    el.textContent = text;
    el.classList.toggle('final', isFinal);
    el.classList.remove('hidden');
    if (autoHideMs > 0) {
      state.finalFlashTimer = setTimeout(() => {
        if (!state.livePreviewActive) el.classList.add('hidden');
      }, autoHideMs);
    }
  }

  function hideMonitorBadge() {
    clearTimeout(state.finalFlashTimer);
    $('live-preview-badge').classList.add('hidden');
  }

  async function loadLivePreviewMedia(rev, elapsedMs, source) {
    if (!state.current) return;
    state.livePreviewActive = true;
    const pid = encodeURIComponent(state.current.id);
    const seekTo = $('video-main').currentTime || 0;
    const seq = ++state.mediaLoadSeq;
    const url = `/api/projects/${pid}/live-preview?rev=${rev}&t=${Date.now()}`;
    const label = source === 'astra_render'
      ? '⚡ 实时重渲染预览 · 新成片已上屏'
      : `⚡ 实时重渲染预览${elapsedMs ? ` · ${elapsedMs}ms NVENC` : ''}`;
    showMonitorBadge(label, false, 0);

    swapVideoSource(url, seekTo, seq, (d) => {
      if (d > 0) {
        if (state.endSec > d || state.endSec <= state.startSec) {
          state.startSec = 0;
          state.endSec = d;
        }
        drawRuler(d);
        renderT1Lane(d);
        renderSilenceLayer(d);
        renderFxLane(d);
        updateTimelineUI();
        updateBoxUI();
      }
    });
  }

  async function loadVersionMedia(version, seekTo = 0, flashFinalVer = null) {
    if (!state.current) return;
    state.activeVersion = version;
    state.livePreviewActive = false;
    const ver = currentVerObj();
    if (!ver) return;

    if (flashFinalVer != null) {
      showMonitorBadge(`✓ v${flashFinalVer} 实时编译上线`, true, 2800);
    } else {
      hideMonitorBadge();
    }

    const pid = encodeURIComponent(state.current.id);
    const seq = ++state.mediaLoadSeq;
    const vUrl = `/api/projects/${pid}/versions/${version}/video?t=${Date.now()}`;

    swapVideoSource(vUrl, seekTo, seq, (d) => {
      const dur = d || ver.metadata.duration_sec;
      if (state.endSec > dur || state.endSec <= state.startSec) {
        state.startSec = 0;
        state.endSec = dur;
      }
      drawRuler(dur);
      renderT1Lane(dur);
      renderSilenceLayer(dur);
      renderFxLane(dur);
      updateTimelineUI();
      updateBoxUI();
    });

    $('btn-download').href = `/api/projects/${pid}/versions/${version}/video`;
    $('btn-download').download = `${state.current.title}_v${version}.mp4`;

    const m = ver.metadata;
    $('video-spec-bar').textContent =
      `v${version} · ${m.width}×${m.height} · ${m.fps.toFixed(1)}fps · ${m.duration_sec.toFixed(2)}s · ${m.codec}/${m.pix_fmt} · ${fmtSize(m.size_bytes)} · ${m.has_audio ? m.audio_codec : '无音轨'} · ${m.faststart_ok ? 'faststart ✓' : 'no-faststart'}`;

    $('filmstrip-img').src = `/api/projects/${pid}/versions/${version}/filmstrip?t=${Date.now()}`;
    try {
      const peaks = await api(`/api/projects/${pid}/versions/${version}/waveform`);
      drawWaveform(peaks);
    } catch {
      drawWaveform([]);
    }

    renderVersionStrip();
    syncCompare();
    updateInspector();
  }

  // ---- Timeline Rendering (Ruler + Waveform + FX History Blocks) ----
  function drawRuler(dur) {
    const c = $('tl-ruler');
    const w = (c.width = c.clientWidth || 900);
    const h = (c.height = 24);
    const ctx = c.getContext('2d');
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = '#0e1016';
    ctx.fillRect(0, 0, w, h);
    const step = dur <= 10 ? 1 : dur <= 30 ? 2 : dur <= 120 ? 10 : 30;
    ctx.strokeStyle = '#364156';
    ctx.fillStyle = '#8b95a7';
    ctx.font = '11px ui-monospace, monospace';
    for (let t = 0; t <= dur; t += step) {
      const x = Math.round((t / Math.max(0.1, dur)) * w);
      ctx.beginPath();
      ctx.moveTo(x, 12);
      ctx.lineTo(x, h);
      ctx.stroke();
      const label = `${Math.floor(t / 60)}:${String(Math.floor(t % 60)).padStart(2, '0')}`;
      ctx.fillText(label, x + 3, 12);
    }
  }

  function drawWaveform(peaks) {
    const c = $('waveform-canvas');
    const w = (c.width = c.clientWidth || 900);
    const h = (c.height = 36);
    const ctx = c.getContext('2d');
    ctx.clearRect(0, 0, w, h);
    if (!peaks || !peaks.length) {
      ctx.fillStyle = '#364156';
      ctx.font = '11px sans-serif';
      ctx.fillText('（本片无音轨 — 可在左侧素材库拖入配音或 BGM）', 10, 22);
      return;
    }
    ctx.fillStyle = 'rgba(34, 211, 238, 0.72)';
    const bw = w / peaks.length;
    peaks.forEach((p, i) => {
      const bh = Math.max(2, p * (h - 6));
      ctx.fillRect(i * bw, (h - bh) / 2, Math.max(1, bw - 1), bh);
    });
  }

  function renderT1Lane(dur) {
    const lane = $('t1-lane');
    if (!lane) return;
    lane.innerHTML = '';
    const segs = state.current?.p0?.transcript || [];
    if (!segs.length) return;
    const safeDur = Math.max(0.1, dur);
    for (const s of segs) {
      const a = Math.max(0, Math.min(safeDur, s.start));
      const b = Math.max(a + 0.08, Math.min(safeDur, s.end));
      const blk = document.createElement('div');
      blk.className = `t1-block ${s.deleted ? 'deleted' : ''}`;
      blk.style.left = `${(a / safeDur) * 100}%`;
      blk.style.width = `${Math.max(1.8, ((b - a) / safeDur) * 100)}%`;
      blk.textContent = s.text;
      blk.title = `${fmtTime(a)}–${fmtTime(b)}\n${s.text}${s.secondary_text ? `\n${s.secondary_text}` : ''}`;
      blk.onclick = (ev) => {
        ev.stopPropagation();
        $('video-main').currentTime = a;
        updateTimelineUI();
      };
      lane.appendChild(blk);
    }
  }

  function renderSilenceLayer(dur) {
    const layer = $('silence-layer');
    if (!layer) return;
    layer.innerHTML = '';
    const sils = state.current?.p0?.silences || [];
    if (!sils.length) return;
    const safeDur = Math.max(0.1, dur);
    for (const s of sils) {
      if (!s.cut) continue;
      const a = Math.max(0, Math.min(safeDur, s.start));
      const b = Math.max(a + 0.05, Math.min(safeDur, s.end));
      const band = document.createElement('div');
      band.className = 'silence-band';
      band.style.left = `${(a / safeDur) * 100}%`;
      band.style.width = `${Math.max(0.6, ((b - a) / safeDur) * 100)}%`;
      band.title = `静音气口 ${a.toFixed(2)}s–${b.toFixed(2)}s (${s.duration.toFixed(2)}s)`;
      layer.appendChild(band);
    }
  }

  function ensureP0() {
    if (!state.current) return null;
    if (!state.current.p0) {
      state.current.p0 = {
        transcript: [],
        silences: [],
        subtitle_style: { enabled: true, preset: 'cinema_bilingual', show_secondary: true, font_size: 0, margin_v: 0, font_name: 'Noto Sans CJK SC' },
        audio_mix: { loudnorm_enabled: false, target_lufs: -14.0, bgm_asset_id: null, bgm_stored_name: '', bgm_volume: 0.30, auto_ducking: true, bgm_fade_in: 0.8, bgm_fade_out: 1.2 },
        zoom_fx: [],
        speed_ramps: [],
      };
    }
    return state.current.p0;
  }

  function renderP0Panel() {
    const p0 = ensureP0();
    if (!p0) return;

    // 1. Silences summary bar
    const sbar = $('p0-silence-bar');
    const sils = p0.silences || [];
    if (sils.length) {
      const cutCount = sils.filter((s) => s.cut).length;
      const cutSec = sils.filter((s) => s.cut).reduce((acc, s) => acc + s.duration, 0);
      sbar.classList.remove('hidden');
      sbar.innerHTML = `
        <span>检测到 <strong>${sils.length}</strong> 处气口（${cutSec.toFixed(1)}s）</span>
        <label class="p0-chk"><input id="p0-cut-silences-all" type="checkbox" ${cutCount > 0 ? 'checked' : ''} />剔除气口</label>
      `;
      $('p0-cut-silences-all').onchange = (e) => {
        for (const s of p0.silences) s.cut = e.target.checked;
        renderP0Panel();
        const d = $('video-main').duration || currentVerObj()?.metadata?.duration_sec || 1;
        renderSilenceLayer(d);
      };
    } else {
      sbar.classList.add('hidden');
    }

    // 2. Subtitle style controls
    const sub = p0.subtitle_style || {};
    $('p0-sub-preset').value = sub.preset || 'cinema_bilingual';
    $('p0-sub-enabled').checked = sub.enabled !== false;
    $('p0-sub-bilingual').checked = sub.show_secondary !== false;

    // 3. Transcript interactive list
    const tlist = $('p0-transcript-list');
    const segs = p0.transcript || [];
    if (!segs.length) {
      tlist.innerHTML = '<div class="muted">点击「🎙 Whisper」本地 GPU 识别或导入 SRT；点击句子可跳转，点 ✂ 删句即自动裁剪视频。</div>';
    } else {
      tlist.innerHTML = '';
      for (const seg of segs) {
        const row = document.createElement('div');
        row.className = `p0-seg ${seg.deleted ? 'deleted' : ''}`;
        row.innerHTML = `
          <div class="p0-seg-top">
            <span class="mono">${seg.start.toFixed(2)}s–${seg.end.toFixed(2)}s</span>
            <button class="nle-btn nle-btn-xs push-right btn-seg-del" type="button">${seg.deleted ? '↩ 恢复' : '✂ 删句'}</button>
          </div>
          <div class="p0-seg-txt"></div>
          ${seg.secondary_text ? '<div class="p0-seg-sub"></div>' : ''}
        `;
        row.querySelector('.p0-seg-txt').textContent = seg.text;
        const subEl = row.querySelector('.p0-seg-sub');
        if (subEl) subEl.textContent = seg.secondary_text;
        row.onclick = () => {
          $('video-main').currentTime = seg.start;
          updateTimelineUI();
        };
        row.querySelector('.btn-seg-del').onclick = (ev) => {
          ev.stopPropagation();
          seg.deleted = !seg.deleted;
          renderP0Panel();
          const d = $('video-main').duration || currentVerObj()?.metadata?.duration_sec || 1;
          renderT1Lane(d);
        };
        tlist.appendChild(row);
      }
    }

    // 4. Audio Mix & Auto-Ducking BGM dropdown
    const mix = p0.audio_mix || {};
    const bgmSel = $('p0-bgm-select');
    const audioAssets = (state.current.assets || []).filter((a) => a.kind === 'audio' || a.kind === 'voiceover');
    bgmSel.innerHTML = '<option value="">（无背景音乐 — 先在「素材」拖入音频）</option>';
    for (const a of audioAssets) {
      const opt = document.createElement('option');
      opt.value = a.id;
      opt.textContent = `🎵 ${a.filename}`;
      bgmSel.appendChild(opt);
    }
    bgmSel.value = mix.bgm_asset_id || '';
    $('p0-bgm-vol').value = String(mix.bgm_volume ?? 0.30);
    $('p0-bgm-vol-val').textContent = `${Math.round((mix.bgm_volume ?? 0.30) * 100)}%`;
    $('p0-auto-duck').checked = mix.auto_ducking !== false;
    $('p0-loudnorm').checked = !!mix.loudnorm_enabled;

    // 5. Zoom FX & Speed Ramps list
    const fxList = $('p0-fx-list');
    fxList.innerHTML = '';
    for (const z of p0.zoom_fx || []) {
      const pill = document.createElement('div');
      pill.className = 'p0-fx-pill';
      pill.innerHTML = `<span>🎥 ${z.label || `${z.scale}× 推镜`} (${z.start.toFixed(1)}–${z.end.toFixed(1)}s)</span><button class="nle-btn nle-btn-xs" type="button">✕</button>`;
      pill.querySelector('button').onclick = () => {
        p0.zoom_fx = p0.zoom_fx.filter((x) => x.id !== z.id);
        renderP0Panel();
      };
      fxList.appendChild(pill);
    }
    for (const r of p0.speed_ramps || []) {
      const pill = document.createElement('div');
      pill.className = 'p0-fx-pill';
      pill.innerHTML = `<span>⚡ ${r.label || `${r.speed}×`} (${r.start.toFixed(1)}–${r.end.toFixed(1)}s)</span><button class="nle-btn nle-btn-xs" type="button">✕</button>`;
      pill.querySelector('button').onclick = () => {
        p0.speed_ramps = p0.speed_ramps.filter((x) => x.id !== r.id);
        renderP0Panel();
      };
      fxList.appendChild(pill);
    }
  }

  async function saveOrCompileP0(compile = false, label = '') {
    const p0 = ensureP0();
    if (!p0 || !state.current) return;
    p0.subtitle_style.preset = $('p0-sub-preset').value;
    p0.subtitle_style.enabled = $('p0-sub-enabled').checked;
    p0.subtitle_style.show_secondary = $('p0-sub-bilingual').checked;
    p0.audio_mix.bgm_asset_id = $('p0-bgm-select').value || null;
    p0.audio_mix.bgm_volume = Number($('p0-bgm-vol').value) || 0.3;
    p0.audio_mix.auto_ducking = $('p0-auto-duck').checked;
    p0.audio_mix.loudnorm_enabled = $('p0-loudnorm').checked;

    const pid = encodeURIComponent(state.current.id);
    if (compile) setGlobalStatus('blue', '0-Token 单次 NVENC 编译 P0 剪辑…');
    try {
      const res = await api(`/api/projects/${pid}/p0/state`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          p0,
          compile,
          base_version: state.activeVersion,
          label: label || undefined,
        }),
      });
      if (res.project) state.current = res.project;
      renderP0Panel();
      if (compile) setGlobalStatus('ok', '就绪');
    } catch (err) {
      setGlobalStatus('red', 'P0 编译失败');
      alert(`P0 编译失败:\n${err.message}`);
    }
  }

  function renderFxLane(dur) {
    const lane = $('fx-lane');
    lane.innerHTML = '';
    if (!state.current) return;
    const safeDur = Math.max(0.1, dur);
    for (const v of state.current.versions) {
      if (v.version === 0 || !v.anchor) continue;
      const s = Math.max(0, Math.min(safeDur, v.anchor.start_sec));
      const e = Math.max(s + 0.1, Math.min(safeDur, v.anchor.end_sec));
      const blk = document.createElement('div');
      blk.className = 'fx-block';
      blk.style.left = `${(s / safeDur) * 100}%`;
      blk.style.width = `${Math.max(3, ((e - s) / safeDur) * 100)}%`;
      blk.textContent = `v${v.version} · ${v.prompt}`;
      blk.title = `${v.label} (${s.toFixed(2)}s–${e.toFixed(2)}s)`;
      blk.onclick = (ev) => {
        ev.stopPropagation();
        loadVersionMedia(v.version, s);
      };
      lane.appendChild(blk);
    }
  }

  function updateTimelineUI() {
    const ver = currentVerObj();
    const dur = Math.max(0.01, $('video-main').duration || (ver ? ver.metadata.duration_sec : 1));
    const cur = $('video-main').currentTime || 0;

    $('tc-readout').textContent = `${fmtTime(cur)} / ${fmtTime(dur)}`;
    $('playhead').style.left = `${(cur / dur) * 100}%`;

    const sPct = (state.startSec / dur) * 100;
    const ePct = (state.endSec / dur) * 100;
    const br = $('sel-bracket');
    br.style.left = `${sPct}%`;
    br.style.width = `${Math.max(0.4, ePct - sPct)}%`;

    $('inp-start-sec').value = state.startSec.toFixed(3);
    $('inp-end-sec').value = state.endSec.toFixed(3);
    $('sel-dur-box').textContent = `${Math.max(0, state.endSec - state.startSec).toFixed(3)}s`;

    const ml = $('markers-layer');
    ml.innerHTML = '';
    for (const mk of state.markers) {
      const pin = document.createElement('div');
      pin.className = 'marker-pin';
      pin.style.left = `${(mk.time_sec / dur) * 100}%`;
      pin.setAttribute('data-label', mk.label);
      ml.appendChild(pin);
    }
    updateInspector();
  }

  function updateBoxUI() {
    const rect = $('box-rect');
    const clearBtn = $('btn-clear-box');
    const ver = currentVerObj();
    if (!state.normBox || !ver) {
      rect.classList.add('hidden');
      clearBtn.classList.add('hidden');
      updateInspector();
      return;
    }
    const { x0, y0, x1, y1 } = state.normBox;
    const l = Math.min(x0, x1), t = Math.min(y0, y1);
    const w = Math.abs(x1 - x0), h = Math.abs(y1 - y0);
    rect.style.left = `${l * 100}%`;
    rect.style.top = `${t * 100}%`;
    rect.style.width = `${w * 100}%`;
    rect.style.height = `${h * 100}%`;
    rect.classList.remove('hidden');
    clearBtn.classList.remove('hidden');

    const pxX = Math.round(l * ver.metadata.width) & ~1;
    const pxY = Math.round(t * ver.metadata.height) & ~1;
    const pxW = Math.max(16, Math.round(w * ver.metadata.width) & ~1);
    const pxH = Math.max(16, Math.round(h * ver.metadata.height) & ~1);
    $('box-coord-tag').textContent = `${pxW}×${pxH} @(${pxX},${pxY})`;
    updateInspector();
  }

  function updateInspector() {
    const ver = currentVerObj();
    if (!ver) return;
    const chips = [];
    if (state.normBox) {
      const l = Math.min(state.normBox.x0, state.normBox.x1);
      const t = Math.min(state.normBox.y0, state.normBox.y1);
      const pxW = Math.round(Math.abs(state.normBox.x1 - state.normBox.x0) * ver.metadata.width) & ~1;
      const pxH = Math.round(Math.abs(state.normBox.y1 - state.normBox.y0) * ver.metadata.height) & ~1;
      const pxX = Math.round(l * ver.metadata.width) & ~1;
      const pxY = Math.round(t * ver.metadata.height) & ~1;
      chips.push(`<span class="nle-tag tag-astra">📐 ${pxW}×${pxH}@(${pxX},${pxY})</span>`);
    } else {
      chips.push(`<span class="nle-tag">全画幅</span>`);
    }
    if (state.markers.length) chips.push(`<span class="nle-tag">📍 ${state.markers.length} 标记</span>`);
    if (state.current.assets.length) chips.push(`<span class="nle-tag">🎞️ ${state.current.assets.length} 素材可见</span>`);
    if (state.current.context_projects.length) chips.push(`<span class="nle-tag">📁 ${state.current.context_projects.length} 关联工程可见</span>`);
    $('inspector-chips').innerHTML = chips.join('');
  }

  // ---- Left Dock Renderers ----
  function renderMediaBin() {
    const list = $('bin-list');
    const assets = state.current?.assets || [];
    $('cnt-bin').textContent = String(assets.length);
    if (!assets.length) {
      list.innerHTML = '<div class="dock-empty">本工程素材库为空。上传的 Logo、BGM、录音、参考帧会持久绑定在这条 MP4 工程中。</div>';
      return;
    }
    list.innerHTML = '';
    const pid = encodeURIComponent(state.current.id);
    for (const a of [...assets].reverse()) {
      const pinned = state.pinnedAssetIds.has(a.id);
      const card = document.createElement('div');
      card.className = `bin-card ${pinned ? 'pinned' : ''}`;
      const url = `/api/projects/${pid}/assets/${a.id}`;
      const isImg = a.kind === 'image' || a.kind === 'frame';
      const isAud = a.kind === 'audio' || a.kind === 'voiceover';
      const iconMap = { broll: '🎞️', subtitle: '📝', audio: '🎵', voiceover: '🎤' };
      card.innerHTML = `
        <div class="bin-card-top">
          ${isImg ? `<img class="bin-thumb" src="${url}" alt="" />` : `<div class="bin-icon">${iconMap[a.kind] || '📎'}</div>`}
          <div class="bin-meta">
            <div class="bin-name" title="${a.filename}">${a.filename}</div>
            <div class="bin-sub">${a.kind} · ${fmtSize(a.size_bytes)}</div>
          </div>
        </div>
        ${isAud ? `<audio class="bin-audio" controls preload="none" src="${url}"></audio>` : ''}
        <div class="row-gap">
          <button class="nle-btn nle-btn-xs btn-pin" type="button">${pinned ? '✓ 已引用' : '+ 引用 @素材'}</button>
          <button class="nle-btn nle-btn-xs nle-btn-danger btn-del push-right" type="button">删</button>
        </div>
      `;
      if (isImg) {
        card.querySelector('.bin-thumb').onclick = () => showInspect(a.filename, `<img src="${url}" style="width:100%;border-radius:6px" />`);
      }
      card.querySelector('.btn-pin').onclick = () => {
        if (state.pinnedAssetIds.has(a.id)) state.pinnedAssetIds.delete(a.id);
        else {
          state.pinnedAssetIds.add(a.id);
          insertAtMention(`@${a.filename}`);
        }
        renderMediaBin();
        renderPinnedStrip();
      };
      card.querySelector('.btn-del').onclick = async () => {
        state.pinnedAssetIds.delete(a.id);
        state.current = await api(`/api/projects/${pid}/assets/${a.id}`, { method: 'DELETE' });
        renderMediaBin();
        renderPinnedStrip();
        updateInspector();
      };
      list.appendChild(card);
    }
  }

  function renderContextProjects() {
    const list = $('ctx-list');
    const ctxs = state.current?.context_projects || [];
    $('cnt-ctx').textContent = String(ctxs.length);
    if (!ctxs.length) {
      list.innerHTML = '<div class="dock-empty">挂载代码仓、实验数据或文档库后，Astra 可直接读取真实指标、公式与图表作为视频补充材料。</div>';
      return;
    }
    list.innerHTML = '';
    const pid = encodeURIComponent(state.current.id);
    for (const c of ctxs) {
      const pinned = state.pinnedCtxIds.has(c.id);
      const card = document.createElement('div');
      card.className = `bin-card ${pinned ? 'pinned' : ''}`;
      card.innerHTML = `
        <div class="bin-name">📁 ${c.label}</div>
        <div class="bin-sub mono" title="${c.path}">${c.path}</div>
        ${c.note ? `<div class="bin-sub">${c.note}</div>` : ''}
        <div class="row-gap">
          <button class="nle-btn nle-btn-xs btn-pin" type="button">${pinned ? '✓ 已重点引用' : '+ 引用 @工程'}</button>
          <button class="nle-btn nle-btn-xs nle-btn-danger btn-del push-right" type="button">解绑</button>
        </div>
      `;
      card.querySelector('.btn-pin').onclick = () => {
        if (state.pinnedCtxIds.has(c.id)) state.pinnedCtxIds.delete(c.id);
        else {
          state.pinnedCtxIds.add(c.id);
          insertAtMention(`@${c.label}`);
        }
        renderContextProjects();
        renderPinnedStrip();
      };
      card.querySelector('.btn-del').onclick = async () => {
        state.pinnedCtxIds.delete(c.id);
        state.current = await api(`/api/projects/${pid}/context-projects/${c.id}`, { method: 'DELETE' });
        renderContextProjects();
        renderPinnedStrip();
        updateInspector();
      };
      list.appendChild(card);
    }
  }

  function renderVersionStrip() {
    if (!state.current) return;
    const strip = $('version-strip');
    const cmpSel = $('compare-select');
    strip.innerHTML = '';
    cmpSel.innerHTML = '';
    for (const v of state.current.versions) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = `ver-btn ${v.version === state.activeVersion ? 'active' : ''}`;
      b.textContent = `v${v.version}`;
      b.title = v.label;
      b.onclick = async () => {
        await api(`/api/projects/${encodeURIComponent(state.current.id)}/active`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ version: v.version }),
        });
        await loadVersionMedia(v.version, $('video-main').currentTime || 0);
      };
      strip.appendChild(b);

      const opt = document.createElement('option');
      opt.value = String(v.version);
      opt.textContent = `A = v${v.version}`;
      cmpSel.appendChild(opt);
    }
    cmpSel.value = String(state.compareVersion);
  }

  function renderCutsTab() {
    const list = $('cuts-list');
    const vers = state.current?.versions || [];
    $('cnt-cuts').textContent = String(vers.length);
    if (!vers.length) return;
    list.innerHTML = '';
    const pid = encodeURIComponent(state.current.id);
    for (const v of [...vers].reverse()) {
      const m = v.metadata;
      const card = document.createElement('div');
      card.className = `bin-card ${v.version === state.activeVersion ? 'pinned' : ''}`;
      card.innerHTML = `
        <div class="bin-name">${v.label}</div>
        <div class="bin-sub mono">${m.width}×${m.height} · ${m.duration_sec.toFixed(2)}s · ${fmtSize(m.size_bytes)} ${v.git_commit ? `· #${v.git_commit}` : ''}</div>
        <div class="row-gap">
          <button class="nle-btn nle-btn-xs btn-use" type="button">${v.version === state.activeVersion ? '当前' : '加载'}</button>
          <button class="nle-btn nle-btn-xs btn-cmp" type="button">对比 A</button>
          ${v.git_commit ? '<button class="nle-btn nle-btn-xs btn-diff" type="button">git diff</button>' : ''}
          ${v.has_storyboard ? '<button class="nle-btn nle-btn-xs btn-sb" type="button">拼图</button>' : ''}
        </div>
      `;
      card.querySelector('.btn-use').onclick = () => loadVersionMedia(v.version, 0);
      card.querySelector('.btn-cmp').onclick = () => {
        state.compareVersion = v.version;
        state.compareOn = true;
        syncCompare();
      };
      const sb = card.querySelector('.btn-sb');
      if (sb) sb.onclick = () => showInspect(`v${v.version} 审片接触表`, `<img src="/api/projects/${pid}/versions/${v.version}/storyboard" style="width:100%;border-radius:6px" />`);
      const df = card.querySelector('.btn-diff');
      if (df) df.onclick = async () => {
        const txt = await (await fetch(`/api/projects/${pid}/versions/${v.version}/diff`)).text();
        const pre = document.createElement('pre');
        pre.className = 'code-pre';
        pre.textContent = txt;
        showInspect(`v${v.version} Code-as-Truth Git Diff (#${v.git_commit})`, pre.outerHTML);
      };
      list.appendChild(card);
    }
  }

  // ---- Persistent Right Director Thread ----
  function isFeedNearBottom(feed) {
    return feed.scrollHeight - feed.scrollTop - feed.clientHeight < 64;
  }

  function syncScrollBottomBtn() {
    const feed = $('director-feed');
    const btn = $('btn-scroll-bottom');
    if (!feed || !btn) return;
    const hasOverflow = feed.scrollHeight > feed.clientHeight + 24;
    const atBottom = isFeedNearBottom(feed);
    state.feedPinnedBottom = atBottom;
    btn.classList.toggle('hidden', !hasOverflow || atBottom);
  }

  function scrollFeedToBottom(force = false) {
    const feed = $('director-feed');
    if (!feed) return;
    if (!force && !state.feedPinnedBottom) {
      syncScrollBottomBtn();
      return;
    }
    state.feedPinnedBottom = true;
    requestAnimationFrame(() => {
      feed.scrollTop = feed.scrollHeight;
      syncScrollBottomBtn();
    });
  }

  function renderDirectorFeed(forceScroll = false) {
    const feed = $('director-feed');
    const msgs = state.current?.messages || [];
    const pid = state.current ? encodeURIComponent(state.current.id) : '';
    const lastId = msgs.length ? msgs[msgs.length - 1].id : '';
    const nextKey = `${pid}:${msgs.length}:${lastId}`;

    const wasPinned = forceScroll || state.feedPinnedBottom || isFeedNearBottom(feed);

    if (state.renderedMsgKey !== nextKey) {
      state.renderedMsgKey = nextKey;
      // Remove all non-live children cleanly, preserving scroll when not pinned
      const liveCard = $('live-director-card');
      feed.innerHTML = '';
      if (!msgs.length) {
        const empty = document.createElement('div');
        empty.id = 'director-empty-box';
        empty.className = 'director-empty';
        empty.innerHTML = `
          <div class="director-empty-title">持久导演线程 · Codex Astra (≥ High)</div>
          <p class="muted">选好下方时间轴区间、在画面框选区域、或在左侧挂载参考工程与素材，直接发自然语言指令即可执行手术刀级 FFmpeg 渲染。</p>`;
        feed.appendChild(empty);
      } else {
        for (const m of msgs) {
          const div = document.createElement('div');
          div.className = `dmsg ${m.role === 'user' ? 'dmsg-user' : m.role === 'error' ? 'dmsg-error' : ''}`;
          const badge = m.role === 'user' ? '你' : m.role === 'error' ? '渲染错误' : `Astra (${m.reasoning_effort || 'high'})`;
          const meta = `${m.anchor_summary || ''}${m.elapsed_ms ? ` · ${(m.elapsed_ms / 1000).toFixed(1)}s` : ''}`;
          let extra = '';
          if (m.role === 'director' && m.version != null) {
            extra = `<img class="dmsg-sb" src="/api/projects/${pid}/versions/${m.version}/storyboard" alt="storyboard" />`;
          }
          div.innerHTML = `
            <div class="dmsg-head"><strong>${badge}</strong><span class="mono">${meta}</span></div>
            <div class="dmsg-body"></div>
            ${extra}
          `;
          div.querySelector('.dmsg-body').innerHTML =
            m.role === 'user' ? escapeHtml(m.text) : renderSafeMarkdown(m.text);
          const img = div.querySelector('.dmsg-sb');
          if (img) {
            img.onclick = () => showInspect(`v${m.version} 审片接触表`, `<img src="${img.src}" style="width:100%;border-radius:6px" />`);
            img.onload = () => { if (state.feedPinnedBottom) scrollFeedToBottom(true); };
          }
          feed.appendChild(div);
        }
      }
      if (liveCard) feed.appendChild(liveCard);
    }

    renderLiveDirectorCard(wasPinned);
  }

  function renderLiveDirectorCard(shouldAutoScroll = false) {
    const feed = $('director-feed');
    if (!feed) return;
    const active = state.jobs.find(
      (j) => j.status === 'running' && (!state.current || j.project_id === state.current.id)
    );
    const prevCard = $('live-director-card');
    const wasPinned = shouldAutoScroll || state.feedPinnedBottom || isFeedNearBottom(feed);

    if (!active) {
      if (prevCard) prevCard.remove();
      if (wasPinned) scrollFeedToBottom(true);
      else syncScrollBottomBtn();
      return;
    }

    const emptyBox = $('director-empty-box');
    if (emptyBox) emptyBox.remove();

    const card = prevCard || document.createElement('div');
    if (!prevCard) {
      card.id = 'live-director-card';
      card.className = 'dmsg dmsg-live';
      feed.appendChild(card);
    } else if (feed.lastElementChild !== card) {
      feed.appendChild(card);
    }

    const elapsedSec = getJobElapsedSec(active);
    card.innerHTML = '';
    const head = document.createElement('div');
    head.className = 'dmsg-head';
    head.innerHTML = `<strong><span class="dot dot-${active.light} pulse"></span> Astra (${active.reasoning_effort}) 实时执行中</strong><span id="live-card-timer" class="mono">${active.id} · ${elapsedSec.toFixed(1)}s</span>`;
    card.appendChild(head);

    const list = document.createElement('div');
    list.className = 'live-step-list';
    for (const st of (active.steps || []).slice(-8)) {
      const item = document.createElement('div');
      item.className = 'live-step-item';
      const ts = document.createElement('span');
      ts.className = 'live-step-ts';
      ts.textContent = st.ts;
      const txt = document.createElement('span');
      txt.textContent = st.label === 'Astra 实时进展' ? st.detail : `${st.label}${st.detail ? ` — ${st.detail}` : ''}`;
      item.appendChild(ts);
      item.appendChild(txt);
      list.appendChild(item);
    }
    if (state.liveRenderDetail) {
      const item = document.createElement('div');
      item.className = 'live-step-item';
      item.style.borderLeftColor = 'var(--accent-hi)';
      item.textContent = state.liveRenderDetail;
      list.appendChild(item);
    }
    card.appendChild(list);

    if (wasPinned) scrollFeedToBottom(true);
    else syncScrollBottomBtn();
  }

  function renderPinnedStrip() {
    const strip = $('pinned-strip');
    if (!state.current || (!state.pinnedAssetIds.size && !state.pinnedCtxIds.size)) {
      strip.classList.add('hidden');
      strip.innerHTML = '';
      return;
    }
    strip.classList.remove('hidden');
    strip.innerHTML = '';
    for (const aid of state.pinnedAssetIds) {
      const a = state.current.assets.find((x) => x.id === aid);
      if (!a) continue;
      const sp = document.createElement('span');
      sp.className = 'pin-chip';
      sp.innerHTML = `<span>@${a.filename}</span><button type="button">✕</button>`;
      sp.querySelector('button').onclick = () => { state.pinnedAssetIds.delete(aid); renderMediaBin(); renderPinnedStrip(); };
      strip.appendChild(sp);
    }
    for (const cid of state.pinnedCtxIds) {
      const c = state.current.context_projects.find((x) => x.id === cid);
      if (!c) continue;
      const sp = document.createElement('span');
      sp.className = 'pin-chip pin-chip-ctx';
      sp.innerHTML = `<span>📁 @${c.label}</span><button type="button">✕</button>`;
      sp.querySelector('button').onclick = () => { state.pinnedCtxIds.delete(cid); renderContextProjects(); renderPinnedStrip(); };
      strip.appendChild(sp);
    }
  }

  function insertAtMention(token) {
    const ta = $('prompt-input');
    if (!ta.value.includes(token)) {
      ta.value = ta.value ? `${ta.value} ${token} ` : `${token} `;
    }
    ta.focus();
  }

  function buildAnchorPayload() {
    return {
      start_sec: Number(state.startSec.toFixed(3)),
      end_sec: Number(state.endSec.toFixed(3)),
      scope: $('scope-select').value,
      norm_box: state.normBox,
      playhead_sec: Number(($('video-main').currentTime || 0).toFixed(3)),
      markers: state.markers,
      pinned_asset_ids: Array.from(state.pinnedAssetIds),
      pinned_context_ids: Array.from(state.pinnedCtxIds),
    };
  }

  function syncCompare() {
    if (!state.current) return;
    const on = state.compareOn && state.current.versions.length > 1;
    $('compare-layer').classList.toggle('hidden', !on);
    $('compare-divider').classList.toggle('hidden', !on);
    $('compare-label-b').classList.toggle('hidden', !on);
    $('compare-select').classList.toggle('hidden', !on);
    $('btn-compare').textContent = on ? 'A/B 对比：开' : 'A/B 对比：关';
    $('btn-compare').classList.toggle('active', on);
    if (!on) return;
    const pid = encodeURIComponent(state.current.id);
    const cmp = $('video-compare');
    cmp.src = `/api/projects/${pid}/versions/${state.compareVersion}/video`;
    cmp.currentTime = $('video-main').currentTime || 0;
    $('compare-label-a').textContent = `A · v${state.compareVersion}`;
    $('compare-label-b').textContent = `B · v${state.activeVersion}`;
    applyCompareSplit();
  }

  function applyCompareSplit() {
    const pct = Math.round(state.compareSplit * 100);
    $('compare-layer').style.clipPath = `inset(0 ${100 - pct}% 0 0)`;
    $('compare-divider').style.left = `${pct}%`;
  }

  // ---- Jobs & Live SSE ----
  function getJobElapsedSec(job) {
    if (job.elapsed_ms && job.elapsed_ms > 0) {
      const created = Date.parse(job.created_at);
      if (job.status === 'running' && Number.isFinite(created)) {
        return Math.max(job.elapsed_ms / 1000, (Date.now() - created) / 1000);
      }
      return job.elapsed_ms / 1000;
    }
    const created = Date.parse(job.created_at);
    return Number.isFinite(created) ? Math.max(0, (Date.now() - created) / 1000) : 0;
  }

  function syncLiveTicker() {
    const active = state.jobs.find(
      (j) => j.status === 'running' && (!state.current || j.project_id === state.current.id)
    );
    if (active && !state.liveTickTimer) {
      state.liveTickTimer = setInterval(() => {
        const cur = state.jobs.find(
          (j) => j.status === 'running' && (!state.current || j.project_id === state.current.id)
        );
        if (!cur) {
          clearInterval(state.liveTickTimer);
          state.liveTickTimer = null;
          return;
        }
        const s = getJobElapsedSec(cur).toFixed(1);
        const t1 = $('live-bar-timer');
        if (t1) t1.textContent = `${s}s`;
        const t2 = $('live-card-timer');
        if (t2) t2.textContent = `${cur.id} · ${s}s`;
      }, 250);
    } else if (!active && state.liveTickTimer) {
      clearInterval(state.liveTickTimer);
      state.liveTickTimer = null;
    }
  }

  async function refreshJobs() {
    const d = await api('/api/jobs');
    state.jobs = d.jobs || [];
    renderLiveJobBanner();
    updateCodeTruthBadge();
    renderLiveDirectorCard(false);
  }

  function renderLiveJobBanner() {
    const active = state.jobs.find((j) => j.status === 'running' && (!state.current || j.project_id === state.current.id));
    const bar = $('live-job-bar');
    syncLiveTicker();
    if (!active) {
      bar.classList.add('hidden');
      state.liveRenderDetail = '';
      setGlobalStatus('ok', '就绪');
      return;
    }
    const modeLabel = active.kind === 'recover_code' ? '自动建模 Code' : '剪辑中';
    setGlobalStatus('amber', `Astra (${active.reasoning_effort}) ${modeLabel}…`);
    bar.classList.remove('hidden');
    const last = active.steps[active.steps.length - 1];
    const elapsedSec = getJobElapsedSec(active).toFixed(1);
    const detailText = state.liveRenderDetail || (last ? `${last.ts} · ${last.detail}` : active.anchor_summary);
    bar.innerHTML = `
      <div class="row-gap">
        <span><span class="dot dot-${active.light} pulse"></span> <strong>${active.id}</strong> · ${active.current_step}</span>
        <span id="live-bar-timer" class="mono push-right">${elapsedSec}s</span>
      </div>
      <div class="muted mono" id="live-bar-detail"></div>
    `;
    $('live-bar-detail').textContent = detailText;
  }

  function connectSSE() {
    const es = new EventSource('/api/events');
    es.addEventListener('job_update', async (ev) => {
      const job = JSON.parse(ev.data);
      const idx = state.jobs.findIndex((x) => x.id === job.id);
      if (idx >= 0) state.jobs[idx] = job;
      else state.jobs.unshift(job);
      renderLiveJobBanner();
      updateCodeTruthBadge();
      if (state.current && job.project_id === state.current.id) {
        renderLiveDirectorCard(false);
        if (job.status === 'error') {
          await loadProject(state.current.id, { keepPlayhead: true, skipMedia: true });
        }
      }
    });

    es.addEventListener('version_created', async (ev) => {
      const d = JSON.parse(ev.data);
      await refreshProjectDropdown(state.current ? state.current.id : null);
      if (state.current && d.project_id === state.current.id) {
        state.liveRenderDetail = '';
        await loadProject(state.current.id, {
          keepPlayhead: true,
          flashFinal: d.version ? d.version.version : null,
        });
      }
    });

    es.addEventListener('code_recovered', async (ev) => {
      const d = JSON.parse(ev.data);
      await refreshProjectDropdown(state.current ? state.current.id : null);
      if (state.current && d.project_id === state.current.id) {
        await loadProject(state.current.id, { keepPlayhead: true, skipMedia: true });
      }
    });

    es.addEventListener('code_changed', async (ev) => {
      const d = JSON.parse(ev.data);
      if (state.current && d.project_id === state.current.id) {
        await loadCodeFiles();
      }
    });

    es.addEventListener('live_render_status', (ev) => {
      const d = JSON.parse(ev.data);
      if (!state.current || d.project_id !== state.current.id) return;
      const badge = $('badge-realtime');
      state.liveRenderDetail = d.detail || '';
      if (d.phase === 'compiling') {
        badge.classList.add('hot');
        badge.textContent = '⚡ 实时重渲染中…';
      } else if (d.phase === 'preview_ready' || d.phase === 'done') {
        badge.classList.remove('hot');
        badge.textContent = '⚡ 实时重渲染 ✓';
        setTimeout(() => { badge.textContent = '⚡ 实时重渲染'; }, 2400);
      } else if (d.phase === 'error') {
        badge.classList.remove('hot');
        badge.textContent = '⚡ 实时重渲染 !';
      } else {
        badge.classList.remove('hot');
      }
      renderLiveJobBanner();
      renderLiveDirectorCard(false);
    });

    es.addEventListener('live_preview_ready', async (ev) => {
      const d = JSON.parse(ev.data);
      if (state.current && d.project_id === state.current.id) {
        await loadLivePreviewMedia(d.rev, d.elapsed_ms, d.source);
      }
    });
  }

  // ---- Uploads, Import, Frame Snap, Voice ----
  function showInspect(title, bodyHtml) {
    $('inspect-title').textContent = title;
    $('inspect-body').innerHTML = bodyHtml;
    $('inspect-modal').classList.remove('hidden');
  }

  async function openImportModal() {
    $('import-modal').classList.remove('hidden');
    try {
      const d = await api('/api/local-videos');
      const box = $('local-videos-box');
      const list = $('local-videos-list');
      if (d.files && d.files.length) {
        box.classList.remove('hidden');
        list.innerHTML = '';
        for (const f of d.files) {
          const b = document.createElement('button');
          b.type = 'button';
          b.className = 'nle-btn nle-btn-xs';
          b.textContent = `🎬 ${f.name} (${fmtSize(f.size_bytes)})`;
          b.onclick = () => importByPath(f.path, '');
          list.appendChild(b);
        }
      } else {
        box.classList.add('hidden');
      }
    } catch {}
  }

  async function importByPath(path, title) {
    setGlobalStatus('blue', '导入母片并构建时间轴…');
    try {
      const proj = await api('/api/projects/import', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path, title: title || undefined }),
      });
      $('import-modal').classList.add('hidden');
      await refreshProjects(proj.id);
      setGlobalStatus('ok', '就绪');
    } catch (e) {
      setGlobalStatus('red', '导入失败');
      alert(`导入失败: ${e.message}`);
    }
  }

  async function uploadPrimaryVideo(file) {
    setGlobalStatus('blue', `上传 ${file.name}…`);
    try {
      const fd = new FormData();
      fd.append('file', file);
      const proj = await api('/api/projects/upload', { method: 'POST', body: fd });
      $('import-modal').classList.add('hidden');
      await refreshProjects(proj.id);
      setGlobalStatus('ok', '就绪');
    } catch (e) {
      setGlobalStatus('red', '上传失败');
      alert(`上传失败: ${e.message}`);
    }
  }

  async function uploadBinAsset(file, kind, note = '', autoPin = true) {
    if (!state.current) return alert('请先新建或打开一个视频工程');
    const fd = new FormData();
    fd.append('kind', kind);
    fd.append('note', note);
    fd.append('file', file);
    const rec = await api(`/api/projects/${encodeURIComponent(state.current.id)}/assets`, {
      method: 'POST',
      body: fd,
    });
    state.current.assets.push(rec);
    if (autoPin) {
      state.pinnedAssetIds.add(rec.id);
    }
    renderMediaBin();
    renderP0Panel();
    renderPinnedStrip();
    updateInspector();
    return rec;
  }

  async function captureFrameToBin(autoPin) {
    if (!state.current) return;
    const t = $('video-main').currentTime || 0;
    const rec = await api(`/api/projects/${encodeURIComponent(state.current.id)}/capture-frame`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ version: state.activeVersion, time_sec: t }),
    });
    state.current.assets.push(rec);
    if (autoPin) {
      state.pinnedAssetIds.add(rec.id);
      insertAtMention(`@${rec.filename}`);
    }
    renderMediaBin();
    renderPinnedStrip();
    updateInspector();
  }

  async function toggleVoice() {
    const btn = $('btn-voice');
    const tag = $('voice-rec-tag');
    if (state.mediaRecorder && state.mediaRecorder.state === 'recording') {
      state.mediaRecorder.stop();
      if (state.speechRec) { try { state.speechRec.stop(); } catch {} }
      btn.classList.remove('nle-btn-rec');
      btn.textContent = '🎤 语音输入/配音';
      tag.classList.add('hidden');
      return;
    }
    if (!state.current) return alert('请先新建或打开一个视频工程');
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
        await uploadBinAsset(f, 'voiceover', '麦克风录制语音指令或选段配音', true);
      };
      mr.start();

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

      btn.classList.add('nle-btn-rec');
      btn.textContent = '⏹ 停止录音';
      tag.classList.remove('hidden');
    } catch (err) {
      alert(`无法开启麦克风: ${err.message}`);
    }
  }

  async function loadConfigForm() {
    const cfg = await api('/api/config');
    $('cfg-backend').value = cfg.agent_backend;
    $('cfg-model').value = cfg.model;
    $('cfg-effort').value = cfg.reasoning_effort === 'xhigh' ? 'xhigh' : 'high';
    $('cfg-nvenc').checked = !!cfg.prefer_nvenc;
    $('cfg-font').value = cfg.font_path || '';
    $('cfg-watch').value = (cfg.watch_dirs || []).join('\n');
  }

  // ---- Events ----
  function bindEvents() {
    document.querySelectorAll('[data-close]').forEach((el) => {
      el.onclick = () => $(el.dataset.close).classList.add('hidden');
    });

    $('project-select').onchange = (e) => { if (e.target.value) loadProject(e.target.value); };
    $('btn-open-import').onclick = openImportModal;
    $('btn-empty-import').onclick = openImportModal;
    $('btn-open-settings').onclick = () => $('settings-modal').classList.remove('hidden');

    // Left Dock Tabs
    const ltabs = [['ltab-p0', 'lpanel-p0'], ['ltab-bin', 'lpanel-bin'], ['ltab-ctx', 'lpanel-ctx'], ['ltab-code', 'lpanel-code'], ['ltab-cuts', 'lpanel-cuts']];
    ltabs.forEach(([t, p]) => {
      $(t).onclick = () => {
        ltabs.forEach(([tt, pp]) => {
          $(tt).classList.toggle('active', tt === t);
          $(pp).classList.toggle('active', pp === p);
        });
        if (t === 'ltab-code') loadCodeFiles();
        if (t === 'ltab-p0') renderP0Panel();
      };
    });

    // P0 Workbench bindings
    $('btn-p0-transcribe').onclick = async () => {
      if (!state.current) return alert('请先打开一个视频工程');
      setGlobalStatus('blue', '本地 GPU Whisper 词级语音识别中…');
      try {
        state.current = await api(`/api/projects/${encodeURIComponent(state.current.id)}/p0/transcribe`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        });
        renderP0Panel();
        const d = $('video-main').duration || currentVerObj()?.metadata?.duration_sec || 1;
        renderT1Lane(d);
        setGlobalStatus('ok', '就绪');
      } catch (err) {
        setGlobalStatus('red', 'Whisper 失败');
        alert(`本地 Whisper 识别失败:\n${err.message}`);
      }
    };

    $('btn-p0-silence').onclick = async () => {
      if (!state.current) return alert('请先打开一个视频工程');
      setGlobalStatus('blue', '检测静音气口中…');
      try {
        state.current = await api(`/api/projects/${encodeURIComponent(state.current.id)}/p0/detect-silence`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ noise_db: -35.0, min_dur: 0.55 }),
        });
        renderP0Panel();
        const d = $('video-main').duration || currentVerObj()?.metadata?.duration_sec || 1;
        renderSilenceLayer(d);
        setGlobalStatus('ok', '就绪');
      } catch (err) {
        setGlobalStatus('red', '气口检测失败');
        alert(`静音气口检测失败: ${err.message}`);
      }
    };

    $('btn-p0-bilingual').onclick = async () => {
      if (!state.current) return alert('请先打开一个视频工程');
      const lang = prompt('双语字幕第二语言（例如 English 或 简体中文）：', 'English');
      if (!lang || !lang.trim()) return;
      try {
        await api(`/api/projects/${encodeURIComponent(state.current.id)}/p0/translate-bilingual`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ target_lang: lang.trim() }),
        });
      } catch (err) {
        alert(`双语翻译启动失败: ${err.message}`);
      }
    };

    $('inp-p0-srt').onchange = async (e) => {
      const f = e.target.files[0];
      e.target.value = '';
      if (!f || !state.current) return;
      const text = await f.text();
      try {
        state.current = await api(`/api/projects/${encodeURIComponent(state.current.id)}/p0/import-srt`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ srt_text: text }),
        });
        renderP0Panel();
        const d = $('video-main').duration || currentVerObj()?.metadata?.duration_sec || 1;
        renderT1Lane(d);
      } catch (err) {
        alert(`SRT 导入失败: ${err.message}`);
      }
    };

    $('p0-bgm-vol').oninput = (e) => {
      $('p0-bgm-vol-val').textContent = `${Math.round(Number(e.target.value) * 100)}%`;
    };

    $('btn-p0-add-zoom').onclick = () => {
      const p0 = ensureP0();
      if (!p0) return;
      const scale = Number($('p0-zoom-scale').value) || 1.8;
      let cx = 0.5, cy = 0.5;
      if (state.normBox) {
        cx = (state.normBox.x0 + state.normBox.x1) / 2;
        cy = (state.normBox.y0 + state.normBox.y1) / 2;
      }
      p0.zoom_fx.push({
        id: `zoom_${Date.now().toString(36)}`,
        start: Number(state.startSec.toFixed(3)),
        end: Number(state.endSec.toFixed(3)),
        cx: Number(cx.toFixed(4)),
        cy: Number(cy.toFixed(4)),
        scale,
        ramp_sec: 0.55,
        label: `推镜 ${scale}×`,
      });
      renderP0Panel();
    };

    $('btn-p0-add-ramp').onclick = () => {
      const p0 = ensureP0();
      if (!p0) return;
      const raw = $('p0-ramp-preset').value || 'bullet_time:0.45';
      const [mode, spdStr] = raw.split(':');
      const speed = Number(spdStr) || 0.5;
      const label = mode === 'bullet_time' ? `子弹时间 ${speed}×` : `${speed}× 变速`;
      p0.speed_ramps.push({
        id: `ramp_${Date.now().toString(36)}`,
        start: Number(state.startSec.toFixed(3)),
        end: Number(state.endSec.toFixed(3)),
        speed,
        mode,
        label,
      });
      renderP0Panel();
    };

    $('btn-p0-compile').onclick = () => {
      const p0 = ensureP0();
      if (!p0) return;
      const tags = [];
      if ((p0.silences || []).some((s) => s.cut)) tags.push('删气口');
      if ((p0.transcript || []).some((s) => s.deleted)) tags.push('文本删句');
      if ($('p0-sub-enabled').checked && (p0.transcript || []).length) tags.push('字幕');
      if ($('p0-bgm-select').value) tags.push($('p0-auto-duck').checked ? 'BGM闪避' : 'BGM混音');
      if ($('p0-loudnorm').checked) tags.push('-14LUFS');
      if ((p0.zoom_fx || []).length) tags.push('平滑推镜');
      if ((p0.speed_ramps || []).length) tags.push('曲线变速');
      const label = tags.length ? tags.join(' + ') : 'P0 实时重编译';
      saveOrCompileP0(true, label);
    };

    $('code-file-select').onchange = (e) => openCodeFile(e.target.value);

    // Primary video upload/import
    const dzv = $('dropzone-video');
    dzv.onclick = () => $('inp-upload-video').click();
    dzv.ondragover = (e) => { e.preventDefault(); dzv.classList.add('dragover'); };
    dzv.ondragleave = () => dzv.classList.remove('dragover');
    dzv.ondrop = (e) => { e.preventDefault(); dzv.classList.remove('dragover'); if (e.dataTransfer.files[0]) uploadPrimaryVideo(e.dataTransfer.files[0]); };
    $('inp-upload-video').onchange = (e) => { if (e.target.files[0]) uploadPrimaryVideo(e.target.files[0]); e.target.value = ''; };
    $('import-path-form').onsubmit = (e) => {
      e.preventDefault();
      const p = $('inp-import-path').value.trim();
      const t = $('inp-import-title').value.trim();
      if (p) importByPath(p, t);
    };

    // Media Bin uploads & drag-drop
    const inferKind = (file) => {
      const n = file.name.toLowerCase();
      if (/\.(srt|ass|vtt)$/.test(n)) return 'subtitle';
      if (file.type.startsWith('image/')) return 'image';
      if (file.type.startsWith('audio/')) return 'audio';
      return 'broll';
    };
    const bdz = $('bin-dropzone');
    bdz.ondragover = (e) => { e.preventDefault(); bdz.classList.add('dragover'); };
    bdz.ondragleave = () => bdz.classList.remove('dragover');
    bdz.ondrop = async (e) => {
      e.preventDefault();
      bdz.classList.remove('dragover');
      for (const f of e.dataTransfer.files) await uploadBinAsset(f, inferKind(f));
    };
    $('inp-bin-img').onchange = (e) => { if (e.target.files[0]) uploadBinAsset(e.target.files[0], 'image'); e.target.value = ''; };
    $('inp-bin-aud').onchange = (e) => { if (e.target.files[0]) uploadBinAsset(e.target.files[0], 'audio'); e.target.value = ''; };
    $('inp-bin-vid').onchange = (e) => { if (e.target.files[0]) uploadBinAsset(e.target.files[0], inferKind(e.target.files[0])); e.target.value = ''; };

    // Linked Context Projects
    $('ctx-form').onsubmit = async (e) => {
      e.preventDefault();
      if (!state.current) return alert('请先打开一个视频工程');
      try {
        const rec = await api(`/api/projects/${encodeURIComponent(state.current.id)}/context-projects`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            path: $('ctx-path').value.trim(),
            label: $('ctx-label').value.trim() || undefined,
            note: $('ctx-note').value.trim(),
          }),
        });
        state.current.context_projects.push(rec);
        state.pinnedCtxIds.add(rec.id);
        $('ctx-path').value = '';
        $('ctx-label').value = '';
        $('ctx-note').value = '';
        renderContextProjects();
        renderPinnedStrip();
        updateInspector();
      } catch (err) {
        alert(`挂载失败: ${err.message}`);
      }
    };

    // Monitor controls
    const vid = $('video-main');
    const cmp = $('video-compare');
    vid.addEventListener('timeupdate', () => {
      if (state.loopSelection && vid.currentTime >= state.endSec) vid.currentTime = state.startSec;
      if (state.compareOn && Math.abs(cmp.currentTime - vid.currentTime) > 0.12) cmp.currentTime = vid.currentTime;
      updateTimelineUI();
    });
    vid.addEventListener('play', () => { $('btn-play').textContent = '⏸'; if (state.compareOn) cmp.play().catch(() => {}); });
    vid.addEventListener('pause', () => { $('btn-play').textContent = '▶'; if (state.compareOn) cmp.pause(); });

    $('btn-play').onclick = () => (vid.paused ? vid.play() : vid.pause());
    const step = (dt) => {
      vid.pause();
      vid.currentTime = Math.max(0, Math.min(vid.duration || 0, (vid.currentTime || 0) + dt));
      updateTimelineUI();
    };
    $('btn-back-big').onclick = () => step(-0.5);
    $('btn-fwd-big').onclick = () => step(0.5);
    $('btn-back-f').onclick = () => step(-1 / (currentVerObj()?.metadata?.fps || 25));
    $('btn-fwd-f').onclick = () => step(1 / (currentVerObj()?.metadata?.fps || 25));

    $('btn-set-in').onclick = () => {
      state.startSec = vid.currentTime || 0;
      if (state.endSec < state.startSec) state.endSec = vid.duration || state.startSec;
      updateTimelineUI();
      schedulePersistTimeline();
    };
    $('btn-set-out').onclick = () => {
      state.endSec = vid.currentTime || 0;
      if (state.startSec > state.endSec) state.startSec = 0;
      updateTimelineUI();
      schedulePersistTimeline();
    };
    $('inp-start-sec').onchange = (e) => {
      const d = vid.duration || currentVerObj()?.metadata?.duration_sec || 0;
      state.startSec = Math.max(0, Math.min(Number(e.target.value) || 0, state.endSec));
      if (state.startSec > d) state.startSec = d;
      vid.currentTime = state.startSec;
      updateTimelineUI();
      schedulePersistTimeline();
    };
    $('inp-end-sec').onchange = (e) => {
      const d = vid.duration || currentVerObj()?.metadata?.duration_sec || 0;
      state.endSec = Math.max(state.startSec, Math.min(Number(e.target.value) || d, d));
      updateTimelineUI();
      schedulePersistTimeline();
    };
    $('scope-select').onchange = () => schedulePersistTimeline();

    $('btn-loop').onclick = () => {
      state.loopSelection = !state.loopSelection;
      $('btn-loop').classList.toggle('active', state.loopSelection);
      if (state.loopSelection) { vid.currentTime = state.startSec; vid.play(); }
    };
    $('btn-marker').onclick = () => {
      const t = Number((vid.currentTime || 0).toFixed(3));
      const label = prompt(`为 ${fmtTime(t)} 添加时间轴标记：`, `节点 #${state.markers.length + 1}`);
      if (label && label.trim()) {
        state.markers.push({ time_sec: t, label: label.trim() });
        updateTimelineUI();
        schedulePersistTimeline();
      }
    };
    $('btn-snap-bin').onclick = () => captureFrameToBin(false);
    $('btn-snap-pin').onclick = () => captureFrameToBin(true);
    $('btn-safe-guides').onclick = () => {
      state.safeGuides = !state.safeGuides;
      $('btn-safe-guides').classList.toggle('active', state.safeGuides);
      $('safe-overlay').classList.toggle('hidden', !state.safeGuides);
    };

    // A/B Compare
    $('btn-compare').onclick = () => { state.compareOn = !state.compareOn; syncCompare(); };
    $('compare-select').onchange = (e) => { state.compareVersion = Number(e.target.value); syncCompare(); };
    const cmpDiv = $('compare-divider');
    let dragCmp = false;
    cmpDiv.onpointerdown = (e) => { dragCmp = true; cmpDiv.setPointerCapture(e.pointerId); e.stopPropagation(); };
    cmpDiv.onpointermove = (e) => {
      if (!dragCmp) return;
      const r = $('media-frame').getBoundingClientRect();
      state.compareSplit = Math.max(0.05, Math.min(0.95, (e.clientX - r.left) / r.width));
      applyCompareSplit();
    };
    cmpDiv.onpointerup = () => { dragCmp = false; };

    // Spatial NormBox on Monitor
    const ov = $('box-overlay');
    let drawing = false, pt0 = null;
    $('btn-box-mode').onclick = () => {
      state.boxMode = !state.boxMode;
      $('btn-box-mode').classList.toggle('active', state.boxMode);
      $('btn-box-mode').textContent = state.boxMode ? '📐 空间框选：开' : '📐 空间框选：关';
      ov.classList.toggle('drawing', state.boxMode);
    };
    $('btn-clear-box').onclick = () => { state.normBox = null; updateBoxUI(); schedulePersistTimeline(); };
    ov.onpointerdown = (e) => {
      if (!state.boxMode) return;
      const r = ov.getBoundingClientRect();
      pt0 = { x: Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)), y: Math.max(0, Math.min(1, (e.clientY - r.top) / r.height)) };
      drawing = true;
      ov.setPointerCapture(e.pointerId);
    };
    ov.onpointermove = (e) => {
      if (!drawing || !pt0) return;
      const r = ov.getBoundingClientRect();
      state.normBox = {
        x0: pt0.x, y0: pt0.y,
        x1: Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)),
        y1: Math.max(0, Math.min(1, (e.clientY - r.top) / r.height)),
      };
      updateBoxUI();
    };
    ov.onpointerup = () => {
      if (!drawing) return;
      drawing = false;
      if (state.normBox && (Math.abs(state.normBox.x1 - state.normBox.x0) < 0.02 || Math.abs(state.normBox.y1 - state.normBox.y0) < 0.02)) {
        state.normBox = null;
      }
      updateBoxUI();
      schedulePersistTimeline();
    };

    // Full-Width Timeline Scrub + Handles
    const lanes = $('tl-lanes');
    let tlDrag = null;
    const tFromX = (cx) => {
      const r = lanes.getBoundingClientRect();
      const frac = Math.max(0, Math.min(1, (cx - r.left) / r.width));
      return frac * (vid.duration || currentVerObj()?.metadata?.duration_sec || 1);
    };
    $('handle-in').onpointerdown = (e) => { e.stopPropagation(); tlDrag = 'in'; lanes.setPointerCapture(e.pointerId); };
    $('handle-out').onpointerdown = (e) => { e.stopPropagation(); tlDrag = 'out'; lanes.setPointerCapture(e.pointerId); };
    lanes.onpointerdown = (e) => {
      tlDrag = 'scrub';
      lanes.setPointerCapture(e.pointerId);
      vid.currentTime = tFromX(e.clientX);
      updateTimelineUI();
    };
    lanes.onpointermove = (e) => {
      if (!tlDrag) return;
      const t = tFromX(e.clientX);
      if (tlDrag === 'scrub') vid.currentTime = t;
      else if (tlDrag === 'in') { state.startSec = Math.min(t, Math.max(0, state.endSec - 0.1)); vid.currentTime = state.startSec; }
      else if (tlDrag === 'out') { state.endSec = Math.max(t, state.startSec + 0.1); vid.currentTime = state.endSec; }
      updateTimelineUI();
    };
    lanes.onpointerup = () => {
      if (tlDrag === 'in' || tlDrag === 'out') schedulePersistTimeline();
      tlDrag = null;
    };

    // Director Feed sticky scroll & jump-to-latest pill
    $('director-feed').addEventListener('scroll', syncScrollBottomBtn, { passive: true });
    $('btn-scroll-bottom').onclick = () => scrollFeedToBottom(true);

    // Director Submit & Voice
    $('btn-voice').onclick = toggleVoice;
    $('director-form').onsubmit = async (e) => {
      e.preventDefault();
      if (!state.current) return alert('请先新建或打开一个视频工程');
      const prompt = $('prompt-input').value.trim();
      if (!prompt) return;
      const effort = $('effort-select').value;
      const anchor = buildAnchorPayload();
      $('prompt-input').value = '';
      state.feedPinnedBottom = true;
      try {
        await api(`/api/projects/${encodeURIComponent(state.current.id)}/direct`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            base_version: state.activeVersion,
            prompt,
            anchor,
            reasoning_effort: effort,
          }),
        });
        await loadProject(state.current.id, { keepPlayhead: true, skipMedia: true });
        scrollFeedToBottom(true);
      } catch (err) {
        alert(`派发失败: ${err.message}`);
      }
    };
    $('prompt-input').addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        $('director-form').requestSubmit();
      }
    });

    // Global NLE Keyboard Shortcuts
    window.addEventListener('keydown', (e) => {
      if (['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement.tagName)) return;
      if (e.code === 'Space') { e.preventDefault(); $('btn-play').click(); }
      else if (e.key === 'i' || e.key === 'I') $('btn-set-in').click();
      else if (e.key === 'o' || e.key === 'O') $('btn-set-out').click();
      else if (e.key === 'm' || e.key === 'M') $('btn-marker').click();
    });

    // Settings
    $('cfg-form').onsubmit = async (e) => {
      e.preventDefault();
      const watchDirs = $('cfg-watch').value.split('\n').map((s) => s.trim()).filter(Boolean);
      const updated = await api('/api/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          agent_backend: $('cfg-backend').value,
          model: $('cfg-model').value,
          reasoning_effort: $('cfg-effort').value,
          prefer_nvenc: $('cfg-nvenc').checked,
          font_path: $('cfg-font').value,
          watch_dirs: watchDirs,
        }),
      });
      $('badge-model').textContent = `${updated.model} · ${updated.reasoning_effort}`;
      $('effort-select').value = updated.reasoning_effort;
      $('cfg-saved').classList.remove('hidden');
      setTimeout(() => $('cfg-saved').classList.add('hidden'), 1500);
    };

    window.addEventListener('resize', () => {
      const d = $('video-main').duration || currentVerObj()?.metadata?.duration_sec;
      if (d) drawRuler(d);
    });
  }

  init().catch((err) => console.error('Video Studio init error:', err));
})();
