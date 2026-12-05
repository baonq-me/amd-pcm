//! Live dashboard served at `/` (polls /persecond every interval).
pub const PAGE: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>amd-pcm sensors</title>
<style>
:root{color-scheme:light;--bg:#f6f6f4;--card:#fff;--ink:#191919;--mute:#666;--line:#e3e3e0;--grid:#ececea;--s1:#257de0;--s2:#f47230;--seq0:#e8f1fc;--seq1:#257de0}
@media (prefers-color-scheme:dark){:root:not([data-theme="light"]){color-scheme:dark;--bg:#121212;--card:#191919;--ink:#efefef;--mute:#9c9c9c;--line:#2d2d2d;--grid:#262626;--s1:#338ced;--s2:#e76624;--seq0:#1c2633;--seq1:#338ced}}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--ink);font:14px/1.5 system-ui,-apple-system,Segoe UI,Roboto,sans-serif}
.wrap{max-width:1100px;margin:0 auto;padding:18px 16px 40px}h1{font-size:22px;margin:0}h2{font-size:15px;margin:0 0 8px}
.mute{color:var(--mute)}.grid{display:grid;gap:10px;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));margin:14px 0}
.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:12px}
.kpi .v{font-size:22px;font-weight:650;display:block;font-variant-numeric:tabular-nums}.kpi .k{font-size:12px;color:var(--mute)}
.two{display:grid;gap:10px;grid-template-columns:1fr 1fr;margin-top:10px}@media(max-width:760px){.two{grid-template-columns:1fr}}
.row{display:grid;grid-template-columns:110px 1fr 140px;gap:8px;align-items:center;font-size:13px;margin:4px 0}
.track{height:10px;background:var(--grid);border-radius:4px;overflow:hidden;display:flex;gap:2px}.track i{display:block;height:100%}
.num{font-variant-numeric:tabular-nums;text-align:right}
.heat{display:grid;grid-template-columns:repeat(auto-fill,minmax(38px,1fr));gap:3px}.heat div{border-radius:4px;padding:4px 0;text-align:center;font-size:11px;font-variant-numeric:tabular-nums}
.legend{display:flex;gap:14px;font-size:12px;color:var(--mute);margin-bottom:6px}.sw{display:inline-block;width:10px;height:10px;border-radius:3px;margin-right:5px}
svg text{font-size:11px;fill:var(--mute)}a{color:var(--s1)}
</style></head><body><div class="wrap">
<h1>amd-pcm sensor server</h1><div class="mute" id="inv">loading…</div>
<div class="grid">
 <div class="card kpi"><span class="k">DRAM read</span><span class="v" id="k_r">–</span></div>
 <div class="card kpi"><span class="k">DRAM write</span><span class="v" id="k_w">–</span></div>
 <div class="card kpi"><span class="k">Package power</span><span class="v" id="k_p">–</span></div>
 <div class="card kpi"><span class="k">System IPC</span><span class="v" id="k_i">–</span></div>
 <div class="card kpi"><span class="k">Instructions / s</span><span class="v" id="k_n">–</span></div>
</div>
<div class="card"><h2>DRAM bandwidth, last 120 samples (GB/s)</h2>
<div class="legend"><span><i class="sw" style="background:var(--s1)"></i>Read</span><span><i class="sw" style="background:var(--s2)"></i>Write</span></div>
<svg id="hist" viewBox="0 0 1000 200" width="100%" preserveAspectRatio="none" style="height:200px"></svg></div>
<div class="two">
 <div class="card"><h2>Memory channels</h2><div class="legend"><span><i class="sw" style="background:var(--s1)"></i>Read</span><span><i class="sw" style="background:var(--s2)"></i>Write</span><span>bar scale = channel peak</span></div><div id="chans"></div></div>
 <div class="card"><h2>L3 hit ratio per CCX</h2><div id="l3"></div><h2 style="margin-top:12px">Core power (W)</h2><div id="cpw"></div></div>
</div>
<div class="card" style="margin-top:10px" id="iocard"><h2>CPU↔GPU and CPU↔NIC (PCIe, MB/s)</h2>
<div class="legend"><span><i class="sw" style="background:var(--s1)"></i>CPU→device</span><span><i class="sw" style="background:var(--s2)"></i>device→CPU</span><span>bar scale = link / port capacity · ⚠ = sources disagree</span></div><div id="io"></div></div>
<div class="card" style="margin-top:10px"><h2>Effective GHz per logical CPU</h2><div class="heat" id="heat"></div></div>
<p class="mute">Endpoints: <a href="/metrics">/metrics</a> · <a href="/persecond">/persecond</a> · <a href="/persecond/10">/persecond/10</a> · <a href="/inventory">/inventory</a> · <a href="/dashboard">/dashboard</a></p>
</div>
<script>
const $=id=>document.getElementById(id);const H=[];let INV=null,PEAK=25600;
const f=(v,d=1)=>v==null?'–':v.toLocaleString(undefined,{maximumFractionDigits:d,minimumFractionDigits:d});
function bars(el,rows){el.innerHTML=rows.map(r=>`<div class="row"><span>${r.n}</span><span class="track" title="${r.t}">${r.parts.map(p=>`<i style="width:${Math.max(0,Math.min(100,p.v*100)).toFixed(1)}%;background:${p.c}"></i>`).join('')}</span><span class="num">${r.t}</span></div>`).join('')}
function hist(){const s=$('hist');const max=Math.max(10,...H.map(h=>Math.max(h.r,h.w)))*1.1;const X=i=>i*1000/119,Y=v=>190-180*v/max;
let g='';for(let i=0;i<=4;i++){const v=max*i/4;g+=`<line x1="0" x2="1000" y1="${Y(v)}" y2="${Y(v)}" stroke="var(--grid)"/><text x="4" y="${Y(v)-2}">${v.toFixed(0)}</text>`}
const off=120-H.length;const pl=k=>H.map((h,i)=>`${X(i+off)},${Y(h[k])}`).join(' ');
s.innerHTML=g+`<polyline points="${pl('r')}" fill="none" stroke="var(--s1)" stroke-width="2" vector-effect="non-scaling-stroke"/><polyline points="${pl('w')}" fill="none" stroke="var(--s2)" stroke-width="2" vector-effect="non-scaling-stroke"/>`}
async function tick(){try{
 if(!INV){INV=await (await fetch('/inventory')).json();PEAK=INV.channel_peak_mbs||PEAK;$('inv').textContent=`${INV.cpu_model} · ${INV.generation} · ${INV.memory} · ${INV.memory_backend}`+(INV.warnings.length?' · ⚠ '+INV.warnings.join('; '):'')}
 const r=await fetch('/persecond');if(!r.ok)return;const m=await r.json();const s=m.system;
 $('k_r').textContent=s.dram_read_mbs!=null?f(s.dram_read_mbs/1000,2)+' GB/s':'–';$('k_w').textContent=s.dram_write_mbs!=null?f(s.dram_write_mbs/1000,2)+' GB/s':f(s.dram_total_mbs/1000,2)+' GB/s total';
 $('k_p').textContent=s.package_watts!=null?f(s.package_watts,1)+' W':'–';$('k_i').textContent=f(s.ipc,2);$('k_n').textContent=f(s.instructions_per_s/1e9,1)+' G';
 H.push({r:(s.dram_read_mbs??s.dram_total_mbs)/1000,w:(s.dram_write_mbs??0)/1000});while(H.length>120)H.shift();hist();
 if(m.memory)bars($('chans'),m.memory.channels.map(c=>({n:`S${c.socket} Ch${c.channel}${c.label?' ['+c.label+']':''}`,parts:c.read_mbs!=null?[{v:c.read_mbs/PEAK,c:'var(--s1)'},{v:c.write_mbs/PEAK,c:'var(--s2)'}]:[{v:c.total_mbs/PEAK,c:'var(--s1)'}],t:c.read_mbs!=null?`${f(c.read_mbs/1000)} / ${f(c.write_mbs/1000)} GB/s`:`${f(c.total_mbs/1000)} GB/s`})));
 bars($('l3'),m.ccx.map(x=>({n:`CCX ${x.ccx}`,parts:[{v:x.l3_hit_ratio??0,c:'var(--s1)'}],t:x.l3_hit_ratio!=null?f(x.l3_hit_ratio*100)+' %':'idle'})));
 const mx=Math.max(1,...m.core_energy.map(c=>c.watts));bars($('cpw'),m.core_energy.map(c=>({n:`core ${c.core}`,parts:[{v:c.watts/mx,c:'var(--s1)'}],t:f(c.watts,2)+' W'})));
 if(m.io){bars($('io'),m.io.devices.map(d=>{const cap=d.capacity_mbs||1;const fm=v=>v==null?'—':f(v,0);return {n:`${d.kind.toUpperCase()} ${d.bdf.slice(5)}`,parts:d.h2d_mbs!=null?[{v:d.h2d_mbs/cap,c:'var(--s1)'},{v:d.d2h_mbs/cap,c:'var(--s2)'}]:[{v:d.total_mbs/cap,c:'var(--mute)'}],t:`${d.disagree?'⚠ ':''}${fm(d.h2d_mbs)} / ${fm(d.d2h_mbs)}`}}));$('io').insertAdjacentHTML('beforeend',`<div class="mute" style="font-size:12px;margin-top:6px">GPU total ${f(m.io.gpu.total_mbs/1000,2)} GB/s · NIC total ${f(m.io.nic.total_mbs/1000,2)} GB/s · sources ${m.io.sources.join(', ')}</div>`)}else{$('iocard').style.display='none'}
 const gmax=Math.max(4.6,...m.cores.map(c=>c.effective_ghz));$('heat').innerHTML=m.cores.map(c=>{const a=Math.min(1,c.effective_ghz/gmax);return `<div title="cpu ${c.cpu} · core ${c.core} · IPC ${f(c.ipc,2)}" style="background:color-mix(in srgb,var(--seq1) ${(a*100).toFixed(0)}%,var(--seq0));color:${a>.55?'#fff':'var(--ink)'}">${c.cpu}<br>${f(c.effective_ghz,1)}</div>`}).join('');
}catch(e){console.error(e)}}
tick();setInterval(tick,1000);
</script></body></html>"##;
