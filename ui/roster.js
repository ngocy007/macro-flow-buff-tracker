/* Team death counter page: mark the raid panel once, start a run, export the result. */
var Roster = (function () {
  var X = { ctx: null, cfg: null, state: { members: [] }, names: {}, img: null, drag: null };

  var TEMPLATE = [
    '<header class="phead"><div><h1>Đếm chết</h1><p>Đọc dấu ✕ trên khung đội (mở tab “Tất Cả”). Ô tên mờ được tính là đồng đội ở xa.</p></div>',
    '<div class="row"><button id="rStart" type="button" class="btn primary">Bắt đầu trận</button><button id="rStop" type="button" class="btn stop">Kết thúc trận</button></div></header>',
    '<section class="panel"><div class="phd"><h2>Tùy chọn</h2></div>',
    '<div class="row"><label><input id="rDeaths" type="checkbox"> Đếm chết</label><label><input id="rNear" type="checkbox"> Đồng đội gần/xa</label></div>',
    '<div class="row" id="rOnly"></div></section>',
    '<section class="panel" id="rResult"><div class="phd"><h2>Tổng kết</h2><div class="row"><button id="rCopy" type="button" class="btn small">Copy ảnh</button><button id="rCsv" type="button" class="btn small">Xuất CSV</button></div></div>',
    '<p id="rSum"></p><p id="rFar"></p><div id="rList" style="display:flex;flex-direction:column;gap:6px"></div></section>',
    '<section class="panel"><div class="phd"><h2>Vùng khung đội</h2><div class="row">',
    '<label>Hàng <input id="rRows" type="number" min="1" max="12" style="width:64px"></label><label>Cột <input id="rCols" type="number" min="1" max="12" style="width:64px"></label>',
    '<button id="rAuto" type="button" class="btn small primary">Tự căn khung</button>',
    '<button id="rShot" type="button" class="btn small">Chụp game</button></div></div>',
    '<p>Kéo chuột bao đúng các ô thành viên (không gồm hàng tab phía trên). Các đường kẻ phải khớp với từng ô.</p>',
    '<canvas id="rCanvas" style="max-width:100%;cursor:crosshair"></canvas></section>',
  ].join('');

  function on(k) { return !X.cfg || X.cfg[k] !== false; }
  function nameOf(m) { return X.names[m.id] || ''; }
  function sorted() { return (X.state.members || []).slice().sort(function (a, b) { return b.deaths - a.deaths || a.id - b.id; }); }
  function clock(ms) { var t = new Date(ms); return [t.getHours(), t.getMinutes(), t.getSeconds()].map(function (n) { return String(n).padStart(2, '0'); }).join(':'); }
  function summary() {
    var s = X.state;
    if (!s.startedAt) return 'Chưa có trận nào.';
    return 'Bắt đầu ' + clock(s.startedAt) + (on('countDeaths') ? ' · tổng ' + (s.deaths || 0) + ' lần chết' : '') + ' · ' + (s.total || 0) + ' người' +
      (s.pausedMs > 1000 ? ' · không đếm được ' + Math.round(s.pausedMs / 1000) + ' giây' : '');
  }

  var rows = {};
  function render() {
    var s = X.state;
    $('#rStart').disabled = !!s.running;
    $('#rStop').disabled = !s.running;
    $('#rSum').textContent = summary() + (s.running ? (s.visible ? ' · đang theo dõi' : ' · TẠM DỪNG: không thấy khung đội') : '');
    var far = (s.members || []).filter(function (m) { return m.slot !== null && !m.near; });
    var farBox = $('#rFar');
    var showFar = s.running && s.visible && on('showNear');
    farBox.textContent = showFar ? 'Đang ở xa (' + far.length + '): ' : '';
    if (showFar) far.forEach(function (m) {
      farBox.appendChild(nameOf(m) ? document.createTextNode(nameOf(m) + '  ') : el('img', { src: m.img, alt: 'thành viên ' + (m.id + 1), style: 'height:20px;margin-right:6px;vertical-align:middle' }));
    });
    // rows are reused so that typing a name is not interrupted by updates
    var box = $('#rList');
    // the death table and its export only make sense when counting
    var counting = on('countDeaths');
    box.style.display = counting ? 'flex' : 'none';
    $('#rCopy').style.display = $('#rCsv').style.display = counting ? '' : 'none';
    if (!(s.members || []).length) { box.innerHTML = ''; rows = {}; return; }
    sorted().forEach(function (m) {
      var r = rows[m.id];
      if (!r) {
        var inp = el('input', { type: 'text', placeholder: 'tên (tùy chọn)', oninput: function () { X.names[m.id] = inp.value; } });
        r = rows[m.id] = el('div', { style: 'display:grid;grid-template-columns:130px 64px minmax(0,220px) minmax(0,1fr);gap:12px;align-items:center;padding:6px 0;border-bottom:1px solid rgba(255,255,255,.08)' },
          el('img', { src: m.img, alt: '', style: 'height:26px;width:130px;object-fit:contain;object-position:left' }), el('strong', {}), inp, el('span', {}));
      }
      r.children[1].textContent = m.deaths + ' lần';
      r.children[1].style.color = m.deaths ? '#ff8a80' : '';
      r.children[3].textContent = m.times.map(clock).join(', ');
      box.appendChild(r);
    });
  }
  function setState(s) {
    if (s.startedAt !== X.state.startedAt) { rows = {}; X.names = {}; var b = $('#rList'); if (b) b.innerHTML = ''; }
    X.state = s;
    if (!document.activeElement || document.activeElement.parentNode.parentNode !== $('#rList')) render();
  }

  function loadImage(src) { return new Promise(function (ok) { var i = new Image(); i.onload = function () { ok(i); }; i.src = src; }); }
  function copyImage() {
    var list = sorted();
    if (!list.length) { X.ctx.toast('Chưa có dữ liệu.', 'warn'); return; }
    Promise.all(list.map(function (m) { return loadImage(m.img); })).then(function (imgs) {
      var half = Math.ceil(list.length / 2), cv = document.createElement('canvas'), g = cv.getContext('2d');
      cv.width = 760; cv.height = 70 + half * 34;
      g.fillStyle = '#14161c'; g.fillRect(0, 0, cv.width, cv.height);
      g.fillStyle = '#fff'; g.font = 'bold 20px sans-serif'; g.fillText('Số lần chết', 16, 30);
      g.font = '14px sans-serif'; g.fillStyle = '#b9bfcc'; g.fillText(summary(), 16, 52);
      list.forEach(function (m, i) {
        var x = i < half ? 16 : 396, y = 66 + (i % half) * 34;
        if (nameOf(m)) { g.fillStyle = '#fff'; g.font = '16px sans-serif'; g.fillText(nameOf(m), x, y + 20); }
        else g.drawImage(imgs[i], x, y + 2, imgs[i].width * 26 / imgs[i].height, 26);
        g.font = 'bold 18px sans-serif'; g.fillStyle = m.deaths ? '#ff8a80' : '#7fd68a';
        g.fillText(String(m.deaths), x + 300, y + 21);
      });
      cv.toBlob(function (blob) {
        navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })])
          .then(function () { X.ctx.toast('Đã copy ảnh, dán vào Zalo/Discord được.', 'ok'); }).catch(X.ctx.fail);
      }, 'image/png');
    });
  }
  function exportCsv() {
    var list = sorted();
    if (!list.length) { X.ctx.toast('Chưa có dữ liệu.', 'warn'); return; }
    var q = function (v) { v = String(v); if (/^[=+\-@]/.test(v)) v = "'" + v; return '"' + v.replace(/"/g, '""') + '"'; };
    var lines = ['Tên,Số lần chết,Thời điểm'].concat(list.map(function (m) {
      return [q(nameOf(m) || 'Thành viên ' + (m.id + 1)), m.deaths, q(m.times.map(clock).join(' '))].join(',');
    }));
    API.invoke('roster_export_csv', { csv: lines.join('\r\n') }).then(function (p) { X.ctx.toast('Đã lưu: ' + p, 'ok'); }).catch(X.ctx.fail);
  }

  function draw() {
    var cv = $('#rCanvas'), c = X.cfg;
    if (!X.img || !c) return;
    cv.width = X.img.width; cv.height = X.img.height;
    var g = cv.getContext('2d'); g.drawImage(X.img, 0, 0);
    var x = c.rect.x * cv.width, y = c.rect.y * cv.height, w = c.rect.width * cv.width, h = c.rect.height * cv.height;
    g.strokeStyle = '#ffd54a'; g.lineWidth = 2;
    for (var i = 0; i < c.rows; i++) for (var j = 0; j < c.cols; j++) {
      g.globalAlpha = skipped(j) ? 0.25 : 1;
      g.strokeRect(x + j * w / c.cols + 2, y + i * h / c.rows + 2, w / c.cols - 6, h / c.rows - 7);
    }
    g.globalAlpha = 1;
  }
  function save() { API.invoke('roster_save_config', { roster: X.cfg }).catch(X.ctx.fail); draw(); }
  function skipped(j) { return (X.cfg.skip || []).indexOf(j) >= 0; }
  function options() {
    $('#rDeaths').checked = on('countDeaths');
    $('#rNear').checked = on('showNear');
    var box = $('#rOnly');
    box.innerHTML = '';
    box.appendChild(document.createTextNode('Chỉ theo dõi các cột: '));
    var all = [];
    for (var j = 0; j < X.cfg.cols; j++) all.push(j);
    all.forEach(function (j) {
      var c = el('input', { type: 'checkbox' });
      c.checked = !skipped(j);
      c.onchange = function () {
        var skip = all.filter(function (k) { return k === j ? !c.checked : skipped(k); });
        if (skip.length === all.length) { c.checked = true; X.ctx.toast('Phải chọn ít nhất một cột.', 'warn'); return; }
        X.cfg.skip = skip; save();
      };
      box.appendChild(el('label', {}, c, ' Cột ' + (j + 1)));
    });
  }
  function point(e) {
    var cv = $('#rCanvas'), r = cv.getBoundingClientRect();
    return { x: clamp((e.clientX - r.left) / r.width, 0, 1), y: clamp((e.clientY - r.top) / r.height, 0, 1) };
  }
  function shot() {
    // uses the game window saved on the setup page
    API.invoke('get_buff_assistant_state').then(function (st) {
      var t = st.config.target;
      if (!t) throw 'Hãy chọn cửa sổ game ở trang “Thiết lập game” trước.';
      return API.invoke('list_buff_capture_windows').then(function (list) {
        var w = list.filter(function (w) { return w.windowTitle === t.windowTitle; })[0];
        if (!w) throw 'Không thấy cửa sổ game.';
        return API.invoke('capture_buff_preview', { windowId: w.id });
      });
    }).then(function (p) { return loadImage(p.dataUrl); }).then(function (i) { X.img = i; draw(); }).catch(X.ctx.fail);
  }

  function init(ctx) {
    X.ctx = ctx;
    $('#rStart').onclick = function () { API.invoke('roster_start').catch(ctx.fail); };
    $('#rStop').onclick = function () { API.invoke('roster_stop').catch(ctx.fail); };
    $('#rCopy').onclick = copyImage;
    $('#rCsv').onclick = exportCsv;
    $('#rShot').onclick = shot;
    $('#rAuto').onclick = function () {
      API.invoke('roster_auto', { rows: parseInt($('#rRows').value, 10) || 6, cols: parseInt($('#rCols').value, 10) || 5 })
        .then(function (c) { X.cfg = c; options(); ctx.toast('Đã căn khung.', 'ok'); shot(); }).catch(ctx.fail);
    };
    ['rows', 'cols'].forEach(function (k) {
      var inp = $(k === 'rows' ? '#rRows' : '#rCols');
      inp.onchange = function () { X.cfg[k] = clamp(parseInt(inp.value, 10) || 1, 1, 12); inp.value = X.cfg[k]; if (k === 'cols') { X.cfg.skip = []; options(); } save(); };
    });
    [['#rDeaths', 'countDeaths'], ['#rNear', 'showNear']].forEach(function (o) {
      $(o[0]).onchange = function () { X.cfg[o[1]] = $(o[0]).checked; save(); render(); };
    });
    var cv = $('#rCanvas');
    cv.addEventListener('pointerdown', function (e) { cv.setPointerCapture(e.pointerId); X.drag = point(e); });
    cv.addEventListener('pointermove', function (e) {
      if (!X.drag) return;
      var p = point(e), a = X.drag;
      if (Math.abs(p.x - a.x) < 0.01 || Math.abs(p.y - a.y) < 0.01) return;
      X.cfg.rect = { x: Math.min(a.x, p.x), y: Math.min(a.y, p.y), width: Math.abs(p.x - a.x), height: Math.abs(p.y - a.y) };
      draw();
    });
    cv.addEventListener('pointerup', function () { if (X.drag) { X.drag = null; save(); } });
    API.invoke('roster_config').then(function (c) { X.cfg = c; $('#rRows').value = c.rows; $('#rCols').value = c.cols; options(); render(); }).catch(ctx.fail);
    API.listen('roster-state', setState);
    API.invoke('roster_state').then(setState).catch(ctx.fail);
  }
  return { TEMPLATE: TEMPLATE, init: init };
})();
