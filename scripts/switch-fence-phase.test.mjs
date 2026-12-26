import assert from 'node:assert/strict';
import test from 'node:test';
import { analyze, fit, phaseOf, replayExtreme } from './switch-fence-phase.mjs';

test('overlay analysis pairs a late upload with its next gap and excludes menu boundaries', () => {
  const run = {preset:'Smooth', presented:[], decoded:[], network_frames:[], graphics:[]};
  for (let i=1; i<=7; ++i) {
    const at=i*16667;
    run.presented.push([i,at-5000,at-1000,at+(i===3?3000:0),0,0,200,0]);
    run.decoded.push([i,at-5000,at-2000]);
    run.network_frames.push([i,i*1500,at-5000]);
    run.graphics.push([i===3?921600:-1]);
  }
  const data={
    runs:[run], presented_columns:['frame','assembled_us','selected_us','presented_us',
      'acquire_us','fence_us','present_us','menu_open'],
    decoded_columns:['frame','submitted_us','decoded_us'],
    network_columns:['frame','rtp_timestamp','assembled_us'],
    graphics_columns:['overlay_upload_pixels'],
  };
  const {upload,clean} = analyze(data).modes[0].overlay;
  assert.equal(upload.frames,1);
  assert.equal(upload.gap,'19.667/19.667');
  assert.equal(upload.next,'13.667/13.667');
  assert.equal(clean.frames,2);
  run.presented[3][7]=1;
  assert.equal(analyze(data).modes[0].overlay.upload.frames,0);
  run.graphics.pop();
  assert.throws(()=>analyze(data));
});

test('advancing the next choice leaves a repeat and lengthens the following fresh gap', () => {
  const run = {
    preset:'Extreme', report:{profile:{fps:60}},
    presented:[
      [1,1000,5000,10000,0,0,200,0],
      [2,11000,12000,26000,0,13000,200,0],
      [3,18000,27000,42000,0,0,200,0],
      [4,43000,45000,58000,0,0,200,0],
    ],
    decoded:[[1,1000,4000],[2,11000,11500],[3,18000,22000],[4,43000,44000]],
  };
  const data = {
    runs:[run], presented_columns:['frame','assembled_us','selected_us','presented_us',
      'acquire_us','fence_us','present_us','menu_open'],
    decoded_columns:['frame','submitted_us','decoded_us'],
  };
  const control = replayExtreme(data);
  assert.equal(control.all.gap, '16.000/16.000');
  assert.equal(control.all.repeats, 0);
  assert.deepEqual(replayExtreme(data,'partial').all, {
    slots:3,changed:1,repeats:1,age:'11.500/14.930',includingRepeats:'15.667/23.820',
    gap:'24.000/31.840',over25:1,
  });
  // Decode finishes just inside the late wait, with no publication margin.
  run.decoded[2][2] = 22999;
  assert.deepEqual(replayExtreme(data,'partial'),control);
  assert.equal(replayExtreme(data,'full').all.repeats,1);
  run.presented[1][7] = 1;
  assert.throws(()=>replayExtreme(data,'full'), /uninterrupted/);
});

test('phase near the end of a refresh survives wrapping and an outlier', () => {
  const period = 1e6/60;
  const p = phaseOf([period-8, period+1, 2*period-1, 2*period+6, 4000]);
  assert(Math.min(p,period-p)<10);
});

test('a late submission cannot move the predicted tick or set its own phase', () => {
  const row = (i,train,delay) => {
    const tick = Math.round(i*1e6/60)+2000;
    const point = t => ({presented_us:t+200, selected_us:t-12000, fence_us:11000,
      present_us:200, buffer_lock_us:0, frame_lock_us:0});
    return {train,a:point(tick-16667),b:{...point(tick+delay),buffer_lock_us:delay}};
  };
  const rows = [row(1,true,0),row(2,true,0),row(3,true,0),
    row(4,false,3000),row(5,false,0)];
  const check = fit(rows,5000);
  assert.equal(check.phaseUs,2000);
  assert.equal(check.heldOut,2);
  assert.equal(check.matched,1);
  assert.equal(check.adjustedMisses,0);
  assert.equal(check.grid, '1.500/2.970');
  rows[3].b.presented_us+=16667;
  assert(fit(rows,5000).maxErrorUs>=19666);
});

test('previous wait and immediate selection flag a skipped successor, with menu exclusion', () => {
  const run = {
    preset:'Extreme',
    presented:[
      [1,1000,5000,20300,0,15000,200,0],
      [2,11000,20500,36900,100,16000,200,0],
      [4,30000,44000,44200,100,0,50,0],
    ],
    decoded:[[1,1000,4000],[2,11000,18000],[3,21500,25000],[4,30000,34000]],
    network_frames:[[1,1500,91000],[2,3000,101000],[3,4500,111500],[4,6000,120000]],
  };
  const data = {
    runs:[run], presented_columns:['frame','assembled_us','selected_us','presented_us',
      'acquire_us','fence_us','present_us','menu_open'],
    decoded_columns:['frame','submitted_us','decoded_us'],
    network_columns:['frame','rtp_timestamp','assembled_us'],
  };
  const hit = analyze(data).modes[0];
  assert.equal(hit.render.atLeast14.frames,1);
  assert.equal(hit.render.atLeast14.lateAtLeast10,1);
  assert.equal(hit.render.atLeast14.lateFloor,'15.799/15.799');
  assert.equal(hit.render.atLeast14.over25,0);
  assert.equal(hit.render.atMost1.frames,1);
  assert.equal(hit.steadyPrompt,1);
  assert.equal(hit.afterOver10,1);
  assert.equal(hit.newer,1);
  assert.equal(hit.skipped,1);
  run.presented[1][5]=0;
  const noWait = analyze(data).modes[0];
  assert.equal(noWait.render.atLeast14.lateAtLeast10,0);
  assert.equal(noWait.prompt,1);
  assert.equal(noWait.afterOver5,0);
  assert.equal(noWait.newer,0);
  run.presented[1][7]=1;
  assert.equal(analyze(data).intervals,0);
  assert.equal(analyze(data).modes[0].render.atLeast14.frames,0);
});

test('Low Latency tail looks back one selection and distinguishes the next repeat', () => {
  const run = {
    preset:'Low Latency',
    presented:[
      [4,11000,30000,33000,100,2000,200,0],
      [5,16000,45200,49500,100,4000,200,0],
      [6,60000,65500,66500,100,500,200,0],
    ],
    decoded:[[1,100,200],[2,1000,2000],[3,5000,8000],[4,11000,15000],
      [5,16000,20000],[6,60000,63000]],
    network_frames:[1,2,3,4,5,6].map(i=>[i,1500*i,100000+i*10000]),
  };
  const data = {
    runs:[run], presented_columns:['frame','assembled_us','selected_us','presented_us',
      'acquire_us','fence_us','present_us','menu_open'],
    decoded_columns:['frame','submitted_us','decoded_us'],
    network_columns:['frame','rtp_timestamp','assembled_us'],
  };
  const result = analyze(data).modes[0].tail;
  assert.equal(result.previousReady,1);
  assert.equal(result.eligible,1);
  assert.equal(result.nextOver25,0);
  assert.equal(result.advancedOver25,1);
  run.network_frames[4][1]+=50;
  assert.equal(analyze(data).modes[0].tail.failedRtp,1);
});
