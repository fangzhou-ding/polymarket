'use strict';
const el=id=>document.getElementById(id);
const displayTime=(ms,full=false)=>ms?new Intl.DateTimeFormat('zh-CN',{timeZone:'Asia/Shanghai',...(full?{month:'2-digit',day:'2-digit'}:{}),hour:'2-digit',minute:'2-digit',second:'2-digit',hour12:false}).format(new Date(ms)):'—';
const fmt=(n,d=2)=>Number.isFinite(n)?Number(n).toFixed(d):'—';
const cash=n=>'$'+fmt(n);
const cents=n=>n==null?'—':Number((n*100).toFixed(2))+'¢';
const label=s=>s.replace(' or below','及以下').replace(' or higher','及以上');
let snap=null,side='yes',selection=null,version=0,trialVersion=0,currentHealth=null,refreshing=false;
const get=async(path,args={})=>{const response=await fetch(path+'?'+new URLSearchParams(args),{cache:'no-store'});const obj=await response.json();if(!response.ok)throw Error(obj.error||response.status);return obj;};
function item(tag,text,className){const n=document.createElement(tag);n.textContent=text;if(className)n.className=className;return n;}
function options(select,choices,value){const existing=select.value;select.replaceChildren(...choices.map(([val,name])=>new Option(name,val)));select.value=choices.some(c=>String(c[0])===String(value??existing))?String(value??existing):String(choices[0]?.[0]??'');}
function chart(){
 const c=el('chart'),ctx=c.getContext('2d'),w=c.clientWidth,h=c.clientHeight,dpr=devicePixelRatio||1;if(!w||!snap)return;
 c.width=Math.round(w*dpr);c.height=Math.round(h*dpr);ctx.scale(dpr,dpr);
 const obs=snap.obs.map(o=>[(o.at-Date.parse(snap.day+'T00:00:00+08:00'))/3600000,o.value]);
 const pred=snap.model.curve.map(([t,v])=>[Number(t.slice(11,13)),v]);const vals=[...obs,...pred].map(x=>x[1]);
 if(!vals.length){ctx.fillText('该市场日暂未归档预报或观测',12,45);return;}
 const lo=Math.floor(Math.min(...vals))-1,hi=Math.ceil(Math.max(...vals))+1;
 const x=h=>32+(w-52)*h/24,y=v=>12+(h-38)*(hi-v)/(hi-lo);
 ctx.font='11px Consolas, monospace';ctx.fillStyle='#52696a';for(let t=lo;t<=hi;t+=Math.max(1,Math.ceil((hi-lo)/4))){ctx.strokeStyle='#e1e9e3';ctx.beginPath();ctx.moveTo(x(0),y(t));ctx.lineTo(x(24),y(t));ctx.stroke();ctx.fillText(t+'°',1,y(t)+4);}
 ctx.textAlign='center';for(const t of [0,6,12,18,24])ctx.fillText(String(t).padStart(2,'0'),x(t),h-4);
 function line(points,color,dashes){ctx.strokeStyle=color;ctx.lineWidth=2.4;ctx.setLineDash(dashes);ctx.beginPath();for(const [i,[t,v]] of points.entries()){if(i)ctx.lineTo(x(t),y(v));else ctx.moveTo(x(t),y(v));}ctx.stroke();ctx.setLineDash([]);}
 line(pred,'#ae743d',[5,4]);line(obs,'#036a60',[]);
 if(obs.length){const [t,v]=obs.at(-1);ctx.fillStyle='#036a60';ctx.beginPath();ctx.arc(x(t),y(v),3.5,0,Math.PI*2);ctx.fill();}
}
function market(){
 if(!snap)return;const cal=snap.calibration,ps=cal.p||snap.model.m1||[],body=el('rows');body.replaceChildren();for(const name of ['yes','no'])el(name).setAttribute('aria-pressed',side===name);
 snap.bands.forEach((b,i)=>{const bk=b[side+'_book'],p=ps[i]==null?null:side==='yes'?ps[i]:1-ps[i];const tr=body.insertRow();tr.className=i===selection?'selected':'';
 const btn=item('button',label(b.label),'rowbtn');btn.setAttribute('aria-pressed',selection===i);btn.onclick=()=>{selection=i;market();el('rows').querySelector('[aria-pressed=true]')?.focus({preventScroll:true});};tr.insertCell().append(btn);
 tr.insertCell().textContent=p==null?'—':fmt(100*p,1)+'%';tr.insertCell().textContent=cents(bk?.bids?.[0]?.[0]);tr.insertCell().textContent=cents(bk?.asks?.[0]?.[0]);tr.insertCell().textContent=!b.open?'停收':bk?.tradable?'推送':bk?.fresh?'快照':'缺行情';});
 const b=snap.bands[selection];if(!b)return;const bk=b[side+'_book'];const line=el('detail');line.replaceChildren(item('h3',label(b.label)+' '+side.toUpperCase()));
 const depths=levels=>levels?.slice(0,3).map(([p,q])=>cents(p)+' × '+fmt(q,1)+' 份').join('，')||'暂无';
 line.append(item('p','买盘　'+depths(bk?.bids)),item('p','卖盘　'+depths(bk?.asks)));
 const ask=bk?.asks?.[0]?.[0];const low=side==='yes'?cal.lo?.[selection]:cal.hi?.[selection]!=null?1-cal.hi[selection]:null;
 const edge=low!=null&&ask!=null&&b.fee!=null?low-ask-b.fee*ask*(1-ask)-snap.config.latency_cost:null;
 line.append(item('p',edge==null?'保守净优势待估。需要校准区间、有效盘口和市场费率。':'按最优卖价试算 1 份，保守净优势 '+fmt(edge*100)+'¢/份。'));
 line.append(item('p','盘口接收 '+displayTime(bk?.at,true)+'　／　费率参数 '+(b.fee==null?'未知':fmt(b.fee*100,2)+'%')));
}
async function trial(){
 const token=el('asset').value;if(!snap||!token)return;const seq=++trialVersion;
 try{const r=await get('/api/trial',{day:snap.day,at:snap.at,token,qty:el('qty').value||0,risk:el('risk').value});if(seq!==trialVersion)return;
 el('trial').textContent='可售 '+r.sold+' 份，净回款 '+cash(r.proceeds)+'，预计实现盈亏 '+cash(r.locked)+'，剩 '+r.remaining+' 份。评分改善 '+cash(r.difference)+'，剩余同日组合最差盈亏 '+cash(r.worst_remaining)+'。';}catch(e){if(seq===trialVersion)el('trial').textContent=e.message;}
}
function draw(){
 const v=snap,cal=v.calibration,acct=v.paper.active,ps=cal.p||v.model.m1||[];const winner=ps.length?ps.indexOf(Math.max(...ps)):null;
 if(selection==null||selection>=v.bands.length)selection=winner??0;
 el('peak').textContent=v.model.observed_peak==null?'暂无':fmt(v.model.observed_peak,1)+'°C';
 el('leader').textContent=winner==null?'暂无':label(v.bands[winner].label)+' · '+fmt(100*ps[winner],0)+'%';el('samples').textContent=(cal.days??0)+' / '+cal.required+' 日';el('cash').textContent=cash(acct.cash/1e6);
 el('stationtime').textContent='最新观测 '+displayTime(v.obs.at(-1)?.at);el('models').textContent=v.model.models.map(m=>m.model+'　'+m.members+' 个成员').join('　／　')||'该时点缺少完整集合预报。';
 el('mode').textContent=el('time').value?'历史回放':'在线模拟';
 const old=!el('time').value && Date.now()-v.at>120000;el('notice').textContent=(old?'数据已过期，最后归档 ':'决策快照 ')+displayTime(v.at,true)+'　／　'+(cal.ready?'按校准概率判断':'当前展示原始模型概率')+'　／　'+(v.blocks.join('、')||'模拟策略已启用');
 chart();market();
 const lots=Object.entries(acct.pos).filter(([,l])=>l.day===v.day&&l.qty>0);el('posControls').classList.toggle('hide',!lots.length);
 el('action').textContent=v.paper.pending?.day===v.day?'模拟订单等待送达':lots.length?'已持有 '+lots.length+' 个方向':'当前市场日空仓';
 el('reason').textContent=v.blocks.join('、')||'按当前盘口和组合限额评估。';
 if(lots.length){options(el('asset'),lots.map(([t,l])=>[t,label(l.label)+' '+(l.yes?'YES':'NO')+' · '+l.qty+' 份']));el('qty').max=acct.pos[el('asset').value].qty;trial();}else{trialVersion++;}
 const fields=[['已实现净盈亏',cash(acct.profit/1e6)],['持有到底对照组现金',cash(v.paper.hold.cash/1e6)],['单市场日风险上限',cash(v.config.day_limit)]];
 el('account').replaceChildren(...fields.map(([k,s])=>{const d=item('div','');d.append(item('dt',k),item('dd',s));return d;}));
 const st=v.settlement;el('settle').textContent=(st.status||'待结算')+'　／　参考赢家 '+(st.reference||'待确认')+'　／　平台赢家 '+(st.platform||'待公布');
 el('refs').textContent=v.forecast_refs.map(r=>r.model+' 首次收到 '+displayTime(r.received,true)+'（批次 '+r.id+'）').join('；');
 el('raw').textContent=v.obs.map(o=>displayTime(o.at)+'　'+o.raw).reverse().join('\n')||'该市场日暂未收到例行报。';el('rules').textContent=v.rules;
 el('csv').href='/api/report.csv?'+new URLSearchParams({from:v.day,to:v.day});
}
function health(h){
 el('archive').textContent='已归档 '+h.snapshots+' 个决策快照，'+h.ws_batches+' 批盘口事件。';
 el('healthData').replaceChildren(...h.sources.map(s=>{const n=item('div','','healthRow');n.append(item('b',s.source),item('small',s.message+'　'+displayTime(s.success)));return n;}));
}
function audit(fills){
 const sums=['active','hold'].map(g=>{const list=fills.filter(f=>f.group===g);return list.reduce((a,b)=>a+b.pnl,0)/1e6;});
 el('pair').replaceChildren(item('div','动态退出已实现盈亏　'+cash(sums[0])),item('div','持有对照已实现盈亏　'+cash(sums[1])));
 el('fillInfo').textContent=fills.length?'含买入、卖出和结算兑付。金额为美元。':'截至当前时点没有模拟成交。';const box=el('fillRows');box.replaceChildren();
 if(fills.length){const tab=document.createElement('table'),head=tab.createTHead().insertRow();for(const t of ['时间','策略','动作','份数','金额','费用','盈亏'])head.append(item('th',t));const body=tab.createTBody();for(const f of fills){const row=body.insertRow();for(const x of [displayTime(f.at),f.group==='active'?'动态':'持有',f.action,f.qty,cash(f.amount/1e6),cash(f.fee/1e6),cash(f.pnl/1e6)])row.insertCell().textContent=x;}box.append(tab);}
}
async function refresh(rebuild=false){
 const seq=++version;refreshing=true;
 try{const h=await get('/api/health');if(seq!==version)return;currentHealth=h;health(h);const days=[...h.days].sort();
 options(el('day'),days.map(d=>[d,d]),el('day').value||h.today);const day=el('day').value;if(!day){el('notice').textContent='服务已启动，等待第一份市场快照。';return;}
 if(rebuild||!el('time').value){const times=await get('/api/timeline',{day});if(seq!==version)return;const prev=el('time').value;
 options(el('time'),[['','最新快照'],...times.map(t=>[String(t),displayTime(t,true)])],prev);}
 const args={day};if(el('time').value)args.at=el('time').value;const v=await get('/api/snapshot',args);if(seq!==version)return;
 const fs=await get('/api/fills',{day,at:v.at});if(seq!==version)return;snap=v;draw();audit(fs);
 }catch(e){if(seq===version){el('mode').textContent='连接异常';el('notice').textContent='更新失败，最后展示的快照已冻结。'+e.message;}}finally{if(seq===version)refreshing=false;}
}
el('day').onchange=()=>{el('time').value='';selection=null;refresh(true);};el('time').onchange=()=>refresh();el('risk').onchange=trial;el('qty').oninput=trial;el('asset').onchange=()=>{el('qty').max=snap.paper.active.pos[el('asset').value].qty;el('qty').value=0;trial();};
for(const s of ['yes','no'])el(s).onclick=()=>{side=s;market();};
new ResizeObserver(chart).observe(el('chart'));refresh(true);
setInterval(()=>{if(!refreshing&&!el('time').value)refresh();},10000);

