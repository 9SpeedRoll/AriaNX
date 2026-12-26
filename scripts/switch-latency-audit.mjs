// Offline Compare 4 audit. Only use differences within a single clock domain.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

function stats(xs) {
  if (!xs.length) return '-';
  xs.sort((a,b) => a-b);
  const rank = (xs.length-1)*.99, i = Math.floor(rank);
  const p99 = xs[i] + (rank-i)*(xs[Math.ceil(rank)]-xs[i]);
  return [xs.reduce((a,b) => a+b,0)/xs.length,p99].map(v => (v/1000).toFixed(3)).join('/');
}

function report(label, rows, fields) {
  console.log(label, rows.length, ...fields.split(' ').map(k => k+'='+stats(rows.map(r => r[k]))));
}

// RendererStats::rendered in video/src/stats.rs. The initial window phase
// isn't saved. Test every possible in-trace start, never fit to GPU time.
export function rendererEvidence(shown, summary) {
  // Benchmark samples are f32 and JSON has four decimal places.
  const fits = (fps, intervals, us, uncertainty = 0) =>
    Math.fround(intervals * 1e6 / (us + uncertainty)) <= fps + 0.00005001 &&
    Math.fround(intervals * 1e6 / (us - uncertainty)) >= fps - 0.00005001;
  const result = {};
  for (const direct of [true, false]) {
    const at = us => direct ? Math.floor(us / 1000) * 1000 : us;
    const period = direct ? 200000 : 250000;
    const matches = [0, 0];
    let largest = 0;
    for (let i = 0; i < shown.length; i++) {
      if (direct && at(shown[i].presented_us) - at(shown[i].selected_us) >= period) continue;
      // Direct starts at the next selection and discounts the first
      // picture. Filtered carries the previous presentation boundary.
      const start = at(direct ? shown[i].selected_us : shown[i].presented_us);
      for (let end = i + 1; end < shown.length; end++) {
        const elapsed = at(shown[end].presented_us) - start;
        // Two individually truncated microsecond stamps can differ by
        // <1 us from the true duration. Direct uses whole ms exactly.
        if (elapsed < period) continue;
        largest = Math.max(largest, end - i);
        for (const [k, fps] of [summary.min, summary.max].entries()) {
          if (fits(fps, end - i, elapsed, direct ? 0 : 1)) {
            matches[k]++;
          }
        }
        if (direct || elapsed > period) break;
      }
    }
    result[direct ? 'direct' : 'filtered'] = matches.join('/');
    if (direct) {
      result.maxObservedIntervals = largest;
      // For a given count, nearest whole ms suffices at these rates.
      let n = 1;
      for (; n <= 10000; n++) {
        const ms = Math.round(n * 1000 / summary.max);
        if (ms >= 200 && fits(summary.max, n, ms * 1000)) break;
      }
      result.minDirectIntervalsForPeak = n > 10000 ? null : n;
    }
  }
  return result;
}

// Fixed presentation opportunities only. No GPU speedup assumed. The
// hindsight variant quantifies the subset that wouldn't steal a future pick.
function extremeReplay(shown, dec, byId, rows) {
  if (!shown.every(p => !p.menu_open && byId.has(p.frame))) {
    console.log('Skipping fixed-slot replay: menu or missing decoder history');
    return;
  }
  assert(dec.every((d,i) => !i || (d.decoded_us >= dec[i-1].decoded_us &&
    d.submitted_us >= dec[i-1].submitted_us)));
  const picks = shown.map(p => byId.get(p.frame));
  assert(picks.every((id,i) => !i || id > picks[i-1]));
  for (const variant of ['recorded','hindsight','reserve','greedy']) {
    let last = -1, prior, changes = 0;
    const fresh = [];
    for (const [i,p] of shown.entries()) {
      const base = picks[i];
      let pick = base;
      if (i && rows[i-1].fence > 5000 && variant !== 'recorded') {
        const limit = variant === 'hindsight' ? (picks[i+1] ?? dec.length) : dec.length;
        const cutoff = p.selected_us + rows[i-1].after - 250;
        for (let j = base + 1; j < limit && dec[j].decoded_us <= cutoff; j++) {
          if (dec[j].decoded_us > p.selected_us) pick = j;
        }
        if (variant === 'reserve' && pick > base) {
          pick--;
          if (dec[pick].decoded_us <= p.selected_us) pick = base;
        }
      }
      if (pick <= last) continue;
      if (pick !== base) changes++;
      if (prior) fresh.push({delay:p.presented_us-dec[pick].submitted_us,
        gap:p.presented_us-prior.presented_us,
        steady:rows[i-1].steady && prior === shown[i-1] });
      prior = p;
      last = pick;
    }
    report('Extreme '+variant, fresh, 'delay gap');
    report('original steady pairs retained', fresh.filter(r=>r.steady), 'delay gap');
    console.log('changed',changes,'repeats',shown.length-1-fresh.length,
      'gaps >25ms',fresh.filter(r=>r.gap>25000).length);
  }
}

function graphicsReport(samples, shown, run) {
  assert.equal(samples.length, shown.length, 'Unpaired graphics rows');
  // A retired GPU sample is not the pass time for the frame being submitted.
  for (const field of ['cpu_submit_us','retired_gpu_us','retired_post_us',
    'retired_upscale_us','retired_sharpen_us','retired_dither_us']) {
    const observed = samples.map(s=>s[field]).filter(v=>v>=0);
    console.log(field, observed.length, stats(observed));
  }
  const area = run.report.runtime.operation_mode === 'handheld' ? 1280*720 : 1920*1080;
  const groups = new Map();
  for (const [i,s] of samples.entries()) {
    if (shown[i].menu_open) continue;
    const px = s.overlay_upload_pixels;
    const overlay = px < 0 ? 'unchanged' : px === 0 ? 'clear' : px === area ? 'full' : 'crop';
    const name = (s.direct ? 'direct' : 'filtered')+' '+overlay;
    if (!groups.has(name)) groups.set(name,[]);
    groups.get(name).push({draw:shown[i].presented_us-shown[i].selected_us,
      fence:shown[i].fence_us,acquire:shown[i].acquire_us});
  }
  for (const [name,rows] of groups) report(name, rows, 'draw fence acquire');
}

export function audit(data, file = 'Compare 4') {
  console.log(file, 'mean/p99 ms');
  const probe = data.decoded_columns.includes('nvdec_wait_us');
  const all = [], workers = [];
  for (const run of data.runs) {
    assert.equal(run.network_dropped_rows, 0);
    function unpack(cols, rows) {
      return rows.map(row => {
        assert.equal(row.length, cols.length);
        return Object.fromEntries(cols.map((key,i) => [key,row[i]]));
      });
    }
    const net = new Map(unpack(data.network_columns,run.network_frames).map(n => [n.frame,n]));
    const dec = unpack(data.decoded_columns,run.decoded);
    const byId = new Map(dec.map((d,i) => [d.frame,i]));
    const shown = unpack(data.presented_columns,run.presented);
    console.log(run.preset, 'FPS min/max matches',
      JSON.stringify(rendererEvidence(shown, run.report.stats.rendered_fps)));
    if (data.graphics_columns) graphicsReport(unpack(data.graphics_columns,run.graphics),shown,run);
    for (const [i,d] of dec.entries()) {
      if (!d.nvdec_mode || !i) continue;
      const prev = dec[i-1];
      const idle = d.worker_start_us-prev.decoded_us;
      const dispatch = d.worker_start_us-Math.max(prev.decoded_us,d.submitted_us);
      const busy = Math.max(0,prev.decoded_us-d.submitted_us);
      const outside = d.decoded_us-d.worker_start_us-d.nvdec_wait_us;
      const send = d.codec_send_us-d.nvdec_wait_us;
      assert(Math.min(dispatch,send,outside-send)>=0);
      d.profile = { idle,dispatch,busy,outside,send,rest:outside-send,dfs:d.nvdec_dfs_us };
      workers.push(d.profile);
    }
    const rows = [], spikes = [];
    for (let i=1;i<shown.length;i++) {
      const a=shown[i-1], b=shown[i];
      if (a.menu_open || b.menu_open) continue;
      const n=net.get(a.frame), m=net.get(b.frame), d=dec[byId.get(b.frame)];
      const ticks = n && m ? (m.rtp_timestamp-n.rtp_timestamp)>>>0 : 0;
      const gap=b.presented_us-a.presented_us, draw=b.presented_us-b.selected_us;
      const steady = b.frame===a.frame+1 && byId.get(a.frame)+1===byId.get(b.frame) &&
        ticks>=1440 && ticks<=1566 && m.assembled_us-n.assembled_us<=25000 && gap<=25000;
      const light=b.acquire_us+b.fence_us<500 && (!probe || b.frame_lock_us+b.buffer_lock_us<500);
      if (light && draw>1000) spikes.push(b.selected_us);
      const fence = b.fence_us;
      // Aggregate fence time can span both sides of selection. Charge
      // *all* elapsed pre-selection time to fences to get a lower bound.
      const earliest = a.presented_us + fence - 1;
      const after = Math.max(0, earliest - b.selected_us);
      const before = Math.max(0, fence - (draw - b.present_us) - 1);
      assert(fence + b.acquire_us + b.present_us <= gap + 1);
      const next = dec[byId.get(b.frame) + 1];
      const r={ steady,light,gap,draw,present:b.present_us,client:b.presented_us-b.assembled_us,
        fence,after,before,
        newer:next?.decoded_us > b.selected_us && next.decoded_us < earliest,
        near:Math.abs(draw - b.present_us - fence) < 500 };
      if (d?.profile) {
        assert(d.submitted_us===b.assembled_us && d.decoded_us===b.decoded_us && b.selected_us>=d.decoded_us);
        Object.assign(r,d.profile);
        r.total=r.dispatch+r.outside+draw;
        assert(r.total<=r.client);
      }
      rows.push(r);
    }
    const deltas=spikes.slice(1).map((t,i)=>t-spikes[i]);
    console.log(run.preset,'spikes',spikes.length,'lags 200/250/300 ±25ms',
      ...[200,250,300].map(ms=>deltas.filter(t=>Math.abs(t-ms*1000)<=25000).length));
    const steady=rows.filter(r=>r.steady);
    const low=steady.filter(r=>r.light);
    report('steady',steady,'client gap draw');
    report('fences',steady,'fence before after');
    for (const [label, group] of [['steady',steady],['all',rows]]) {
      const slow=group.filter(r=>r.fence>5000);
      console.log(label,'fences >5ms',slow.length,'must start before selection',
        slow.filter(r=>r.before>0).length,'within 0.5ms of draw excluding present',
        slow.filter(r=>r.near).length,'>5ms after selection guaranteed',
        slow.filter(r=>r.after>5000).length,'newer decoded before earliest fence end',
        slow.filter(r=>r.newer).length);
    }
    report('short waits',low,'draw');
    report('short waits >1ms',low.filter(r=>r.draw>1000),'draw present');
    if (run.preset === 'Extreme') extremeReplay(shown, dec, byId, rows);
    all.push(...rows);
  }
  const base=all.filter(r=>r.steady && r.light && (!probe || r.total!=null));
  for (const spike of [false,true]) {
    report(spike?'steady spike':'steady ordinary',base.filter(r=>(r.draw>1000)===spike),
      'draw present gap client'+(probe?' dispatch outside total':''));
  }
  const long=all.filter(r=>r.gap>50000);
  report('over 50ms',long,'gap draw');
  if (!probe) return;
  report('workers',workers,'busy dispatch outside send rest');
  for (const idle of [false,true]) {
    report(idle?'idle >=25ms':'idle <25ms',workers.filter(r=>!r.dfs && (r.idle>=25000)===idle),'send');
  }
  for (const group of [base,all.filter(r=>r.steady && r.total!=null)]) {
    const high=group.filter(r=>r.total>=2000);
    console.log('steady >=2ms',high.length,'of',group.length,
      'draw >=2ms',high.filter(r=>r.draw>=2000).length,
      'outside >=2ms',high.filter(r=>r.outside>=2000).length,'each part <2ms',
      high.filter(r=>Math.max(r.dispatch,r.outside,r.draw)<2000).length,
      'both outside and draw >1ms',high.filter(r=>r.outside>1000 && r.draw>1000).length);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  for (const file of process.argv.slice(2)) audit(JSON.parse(readFileSync(file)), file);
}
