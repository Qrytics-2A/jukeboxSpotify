import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const code=ts.transpile(readFileSync(new URL('../src/movement.ts',import.meta.url),'utf8'),{target:ts.ScriptTarget.ES2022,module:ts.ModuleKind.CommonJS});
function clock(reduced=false){
	let now=100, next=0;
	const queue=new Map();
	const api={};
	new Function('exports','performance','window','requestAnimationFrame','cancelAnimationFrame',code)(
		api, {now:()=>now}, {matchMedia:()=>({matches:reduced})},
		cb=>{queue.set(++next,cb);return next;}, id=>queue.delete(id));
	function advance(delta){
		now+=delta;
		const batch=[...queue.values()];
		queue.clear();
		batch.forEach(cb=>cb(now));
	}
	return {...api,advance,queue};
}
const pet=()=>({style:{},dataset:{}});
const perch={left:false,room:2.5,leftRoom:2,rightRoom:2,duration:4000,start:0};

test('Both pets walk across, turn in place on interruption, and sit again',()=>{
	for(const i of [0,1]){
		const {walk,advance,queue}=clock();
		const el=pet();
		const from={i,onRight:false,pair:false,outer:false};
		const move=walk(el,from);
		const start=el.style.left;
		move.update({...from,onRight:true});
		advance(480);
		assert.equal(el.dataset.moving,'walk');
		assert.equal(el.style.zIndex,i ? '-1' : '1');
		const midway=el.style.left;
		assert.ok(parseFloat(midway)>parseFloat(start));
		move.update(from);
		assert.equal(el.style.left,midway);
		advance(2000);
		assert.equal(el.style.left,start);
		assert.equal(el.dataset.moving,undefined);
		assert.equal(queue.size,0);
	}
});
test('Fast skips redirect one flight and land on the selected side',()=>{
	const {fly,advance,queue}=clock();
	const el=pet(),bird=fly(el,perch);
	bird.update({...perch,start:100});
	advance(1400);
	assert.equal(el.dataset.moving,'fly');
	const before=el.style.left;
	bird.update({...perch,start:1500,left:true});
	assert.equal(queue.size,1);
	advance(0);
	assert.equal(el.style.left,before);
	advance(3999);
	assert.equal(el.dataset.moving,'fly');
	advance(1);
	assert.equal(el.style.left,'24%');
	assert.equal(el.dataset.moving,undefined);
	assert.equal(queue.size,0);
});
test('Reduced motion and pet removal leave no timers',()=>{
	const {fly,walk,queue}=clock(true);
	const bird=pet();
	fly(bird,perch).update({...perch,start:100,left:true});
	const from={i:0,onRight:false,pair:false,outer:false};
	walk(pet(),from).update({...from,onRight:true});
	assert.equal(queue.size,0);
	assert.equal(bird.style.left,'24%');
	const active=clock();
	const action=active.fly(pet(),{...perch,start:100});
	action.destroy();
	assert.equal(active.queue.size,0);
});

test('A chase passes behind and in front, ending at the original seats',()=>{
	const {walk,advance,queue}=clock();
	const animals=[0,1].map(i=>{
		const node=pet();
		const cfg={i,onRight:i===1,pair:false,outer:false};
		const move=walk(node,cfg);
		const home=node.style.left;
		move.update({...cfg,start:100,chase:true});
		return {node,home,cfg,move};
	});
	advance(250);
	for(const {node} of animals) assert.equal(node.dataset.moving,'watch');
	advance(900);
	const [a,b]=animals.map(v=>v.node);
	assert.equal(a.dataset.moving,'chase');
	assert.notEqual(a.style.zIndex,b.style.zIndex);
	const first=a.style.zIndex;
	advance(1700);
	assert.notEqual(a.style.zIndex,first);
	advance(900);
	for(const {node,home,cfg,move} of animals){
		assert.equal(node.style.left,home);
		assert.equal(node.dataset.moving,'watch');
		move.update(cfg);
		assert.equal(node.dataset.moving,undefined);
	}
	assert.equal(queue.size,0);
});

test('Preview can replay without Spotify, leave the tab and discard unsaved colors',()=>{
	const source=readFileSync(new URL('../src/App.svelte', import.meta.url),'utf8');
	const slice=(a,b)=>source.slice(source.indexOf(a),source.indexOf(b));
	const preview=ts.transpile([
		'let menuOpen=true,editing=true,choosingPets=true,confirming=false,confirmTimer;',
		'let finish={color:"oak"},draft={color:"blue"};',
		slice('const SCHEDULE:', 'const discCache'),
		slice('let previewRun =','function runChange('),
		slice('function closeMenu()', 'function toggleLogin('),
		'return {play:previewMotion,view:()=>[previewStart,previewPhase,previewSwap,editing?draft:finish],closeMenu}'
	].join('\n'),{target:9});
	const timers=new Map();
	let id=0,now=100,cleanup;
	const api=new Function('$state','$derived','$effect','draftPets','draftLayout','layoutPets','performance','setTimeout','clearTimeout','interactive',preview)(
		x=>x,x=>x,fn=>{cleanup=fn()},7,{swap:false},()=>[],{now:()=>now},
		(fn,d)=>{timers.set(++id,{fn,at:now+d});return id},k=>timers.delete(k),()=>{}
	);
	function advance(delta){
		now+=delta;
		for(const [id,t] of timers) if(t.at<=now){timers.delete(id);t.fn();}
	}
	api.play('record');
	for(const [delay,phase] of [[0,'pop'],[950,'hold'],[1150,'swap'],[700,'rest'],[600,'drop']]){
		advance(delay);
		assert.equal(api.view()[1],phase);
	}
	api.play('record');
	advance(600);
	assert.equal(api.view()[1],'pop');
	advance(3400);
	assert.equal(api.view()[0],0);
	api.play('walk');
	assert(api.view()[2]);
	advance(1450);
	assert(!api.view()[2]);
	api.play('record');
	cleanup();
	assert.equal(timers.size,0);
	assert.equal(api.view()[0],0);
	assert.equal(api.view()[3].color,'blue');
	api.closeMenu();
	assert.equal(api.view()[3].color,'oak');
});

test('Miniature flight uses transforms and cancels on teardown',()=>{
	const c=clock();
	const node={...pet(),classList:{contains:n=>n==='miniPet'}};
	const action=c.fly(node,perch);
	const first=node.style.transform;
	action.update({...perch,left:true});
	c.advance(200);
	assert.match(node.style.transform,/translate3d/);
	assert.notEqual(node.style.transform,first);
	assert.equal(node.style.width,undefined);
	action.destroy();
	assert.equal(c.queue.size,0);
});

test('Menu stays at full size at every work area corner',()=>{
	const s=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const body=s.slice(s.indexOf('const [left, above'),s.indexOf('let grip =')).split('});')[0];
	const calculate=new Function('place','window','margins','editing','menuHeight','moved','menuShift',ts.transpile(body,{target:9}));
	for(const left of [100,960,1820]) for(const above of [90,520,1010]) {
		const margins=[Math.max(0,left-580),Math.max(0,above-500),Math.max(0,1920-left-580),Math.max(0,1040-above-464)];
		for(const x of [-5000,5000]) for(const y of [-5000,5000]){
			const p=calculate({menuArea:[left,above,1920,1040]}, {},margins,true,467,{x,y},0);
			assert.equal(left+p.x,x<0?142:1778);
			assert.equal(above+p.y,y<0?6:567);
		}
	}
});

test('Preview skips duplicate tiles, catches up after dropped frames and releases its loop',()=>{
	const s=readFileSync(new URL('../src/preview.ts',import.meta.url),'utf8');
	const code=ts.transpile(s,{target:9,module:ts.ModuleKind.CommonJS});
	const api={},draws=[];
	let tick,stopped;
	class Image { complete=true; naturalWidth=2048; decode(){return Promise.resolve()} }
	new Function('exports','require','Image','performance','requestAnimationFrame','cancelAnimationFrame',code)(
		api,url=>({default:url}),Image,{now:()=>0},fn=>{tick=fn;return 1},id=>stopped=id);
	const ctx={clearRect(){},fillRect(){},drawImage(img,x,y){draws.push([img.src,x,y])}};
	const node={getContext:()=>ctx,parentElement:{dataset:{}}};
	const job=api.sprite(node,{i:1,row:12,collar:'#abcdef'});
	tick(5);
	assert.equal(draws.length,2);
	node.parentElement.dataset.moving='chase';
	tick(10);tick(190);
	assert.deepEqual(draws.at(-1),['./chase.png',8*128,12*128]);
	job.destroy();
	assert.equal(stopped,1);
});

test('Pet actions use a 25% food chance, species sounds and independent timers',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const body=source.slice(source.indexOf('const voices ='),source.indexOf('import { walk'));
	const play=[], timers=new Map();
	let chance=0, id=0;
	class Audio {
		constructor(name){ this.name=name; }
		play(){play.push(this.name);return Promise.resolve()}
		pause(){}
	}
	const code=ts.transpile("const purrUrl='purr',bark='bark',chirp='chirp',crunch='crunch',bite='bite';let serial=0,clickSounds=true,clickVolume=50;const reactions=[0,0,0];"+body+";return {reward,reactions,mute:()=>clickSounds=false}",{target:9});
	const api=new Function('Audio','Math','onMount','setTimeout','clearTimeout',code)(
		Audio,{random:()=>chance},()=>{},fn=>{timers.set(++id,fn);return id},k=>timers.delete(k));
	chance=0.25;
	for(const i of [0,1,2]) api.reward(i);
	assert.deepEqual(play,['purr','bark','chirp']);
	assert.ok(api.reactions.every(v=>v>0));
	chance=0.249;
	for(const i of [0,1,2]) api.reward(i);
	assert.deepEqual(play.slice(3),['purr','bite','bark','bite','chirp','crunch']);
	assert.ok(api.reactions.every(v=>v<0));
	assert.equal(timers.size,3);
	api.mute();api.reward(0);
	assert.equal(play.length,9);
	for(const fn of timers.values()) fn();
	assert.deepEqual(api.reactions,[0,0,0]);
	assert.doesNotMatch(source.slice(source.indexOf('{#snippet petButton'),source.indexOf('{#snippet record')), /oncontextmenu|shiftKey/);
});

test('Opening, dragging and closing Settings never resize the native overlay',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	assert.doesNotMatch(source,/menuSpace|pendingOrigin|100vw - 1160px/);

    const expression=source.match(/class="stage"[^>]*style:transform=\{(`[^`]+`)\}/)?.[1];
    assert.ok(expression,'Stage must translate both margin coordinates without reflow');
    const transform=new Function('margins','return '+expression);
    for(const [x,y] of [[0,0],[-328.5,84],[2330,-97.25]]) {
        assert.equal(transform([x,y,0,0]),'translate3d('+x+'px, '+y+'px, 0)');
    }
	const native=readFileSync(new URL('../src-tauri/src/lib.rs',import.meta.url),'utf8');
	assert.doesNotMatch(native,/menu_space/);
});

test('Dragging up and left across the old expansion boundary preserves pointer offset',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const block=source.slice(source.indexOf('let grip ='),source.indexOf('let menuOpen ='));
	const run=new Function('$state','place','editing','menuHeight','panel',
		ts.transpile('let moved=null;'+block+';return {grab,slide,state:()=>({moved})}',{target:9}));
	const pointer={isPrimary:true,button:0,buttons:1,pointerId:1,clientX:100,clientY:100,
		currentTarget:{setPointerCapture(){},hasPointerCapture(){return true}}};
	for(const [editing,h,half] of [[true,480,136],[false,268,84]]){
		const api=run(x=>x,{menuArea:[300,600,1920,1040]},editing,h,{x:0,y:-h});
		api.grab(pointer);
		api.slide({...pointer,buttons:0,clientX:5000});
		api.slide({...pointer,pointerId:2,clientX:5000});
		assert.equal(api.state().moved,null);
		api.slide({...pointer,clientX:-5000});
		assert.equal(api.state().moved.x,half+6-300);

		api.slide({...pointer,clientX:5000});
		assert.equal(api.state().moved.x,1920-300-half-6);
		const upperLeft=run(x=>x,{menuArea:[1406,795,1920,1040]},editing,h,{x:0,y:-h});
		const start={...pointer,clientX:1746,clientY:975-h};
		upperLeft.grab(start);
		for(let d=0;d<=700;d++){
			upperLeft.slide({...start,clientX:start.clientX-d,clientY:start.clientY-d});
			assert.deepEqual(upperLeft.state().moved,{x:0-d,y:Math.max(-789,-h-d)});
		}
	}
});

test('Appearance tabs retain their anchor while the box crosses the midpoint',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const layout=source.slice(source.indexOf('const menuShift ='),source.indexOf('let grip ='));
	const calc=new Function('$derived','place','panelOffset','preferredSide','editing','choosingPets','zoom',
		ts.transpile('const $state=x=>x;'+layout+';return {panel,menuHeight}',{target:9}));
	const derived=Object.assign(x=>x,{by:f=>f()});
	for(const side of [-1,1]){
		const render=(x,tab)=>calc(derived,{menuArea:[x,700,1920,1080]},()=>430,side,true,tab,1);
		assert.deepEqual(render(959,true),render(961,false));
		assert.equal(render(959,true).panel.x,side*430);
		assert.equal(render(959,true).menuHeight,480);
	}
});

test('Song tooltip stays beside the box at the upper edge and clears the bird',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const calc=source.slice(source.indexOf('const lineTop ='),source.indexOf('const shadow ='));
	const top=new Function('place','zoom','petMask','lineHeight','$derived',ts.transpile(calc+';return lineTop',{target:9}));
	for(const h of [41,52,88]){
		for(const mask of [0,3,7]){
			const y=top({menuArea:[620,216,1920,1040]},1,mask,h,{by:f=>f()});
			assert.equal(216+y,228);
			for(const zoom of [0.45,0.7,1]){
				const above=top({menuArea:[620,800,1920,1040]},zoom,mask,h,{by:f=>f()});
				assert.equal(Math.round(-above-h),Math.round((mask&4?252:200)*zoom+16));
			}
		}
	}
});

test('First layout acknowledges both preferences and position after the DOM update',async()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const block=source.slice(source.indexOf('let positioned ='),source.indexOf('let place ='));
	for(const order of [true,false]){
		let ack=0,render;
		const set=new Function('$state','$effect','tick','window',ts.transpile(block+
			';return v=>{if(v) positioned=true;else prefsLoaded=true}',{target:9}))(
			v=>v,fn=>render=fn,()=>Promise.resolve(),{jukebox:{layoutReady:()=>ack++}});
		render();set(order);render();await Promise.resolve();assert.equal(ack,0);
		set(!order);render();assert.equal(ack,0);await Promise.resolve();assert.equal(ack,1);
		render();await Promise.resolve();assert.equal(ack,1);
	}
});

test('Drag frames send pets around the jukebox before release, but not at a shared seam',()=>{
    const bridge=readFileSync(new URL('../src/bridge.ts',import.meta.url),'utf8');
    const source=bridge.slice(bridge.indexOf('onPlace: (cb)'),bridge.indexOf('setOnTop: (on)'));
    const listeners={};
    const on=(name,listener)=>{listeners[name]=listener;return ()=>delete listeners[name];};
    const subscribe=new Function('on','subscribed','received',ts.transpile(
        'return ({'+source+'}).onPlace',{target:9}))(on,()=>{},0);
    const pixels=readFileSync(new URL('../src/pixels.ts',import.meta.url),'utf8');
    const layout=new Function(ts.transpile(pixels.slice(pixels.indexOf('export function layoutPets'),
        pixels.indexOf('export function panelOffset')).replace('export ','')+';return layoutPets',{target:9}))();
    for(const swap of [false,true]) for(const left of [false,true]){
        const {walk,advance}=clock();
        const id=Number(left===swap);
        const node=pet();
        let move;
        const stop=subscribe(p=>{
            const cfg=layout(3,swap,200,p.leftRoom,p.rightRoom)[id];
            if(move) move.update(cfg);
            else move=walk(node,cfg);
        });
        listeners['jukebox:place']({leftRoom:900,rightRoom:4540});
        const frame=(l,r)=>listeners['jukebox:drag-frame']({margins:[0,0,0,0],leftRoom:l,rightRoom:r});
        frame(2560,2880);
        assert.equal(node.dataset.moving,undefined);
        frame(left?110:5330,left?5330:110);
        assert.equal(node.dataset.moving,'walk');
        advance(400);
        frame(left?100:5340,left?5340:100);
        advance(1800);
        assert.equal(node.dataset.moving,undefined);
        assert.equal(parseFloat(node.style.left)>50,left);
        stop();
    }
});

test('Lid, Settings and keyboard share the 45 to 300 percent range',()=>{
    const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
    const limits=source.slice(source.indexOf('const ZOOM_MIN'),source.indexOf('const PEG'));
    const handlers=source.slice(source.indexOf('let zoom ='),source.indexOf('function onPadKey'));
    const saved=[];
    const api=new Function('$state','window','cancelAnimationFrame','requestAnimationFrame','playClick','show','unfocus',
        ts.transpile(limits+handlers+';return {sizeDown,sizeMove,sizeUp,sizeKey,setZoom}',{target:9}))(
        x=>x,{jukebox:{setSize:(v,fin)=>{if(fin)saved.push(v)}}},()=>{},cb=>cb(),()=>{},()=>{},()=>{});
    api.sizeDown({button:0,screenY:800,currentTarget:{setPointerCapture(){}}});
    api.sizeMove({screenY:100});
    api.sizeUp();
    api.sizeKey({key:'ArrowUp',preventDefault(){}});
    api.sizeKey({key:'ArrowDown',preventDefault(){}});
    api.setZoom(0,true);
    api.setZoom(1,true);
    assert.deepEqual(saved,[3,3,2.95,0.45,1]);
    assert.match(source,/id="box-size"[^>]*max=\{ZOOM_MAX \* 100\}/);
});

test('Settings and Appearance fit all corners at native and 150% reading sizes',()=>{
    const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
    const layout=source.slice(source.indexOf('const menuShift ='),source.indexOf('let grip ='));
    const calc=new Function('$derived','place','panelOffset','preferredSide','editing','zoom',
        ts.transpile('const $state=x=>x;'+layout+';return {panel,menuHeight}',{target:9}));
    const derived=Object.assign(x=>x,{by:f=>f()});
    for(const [w,h,uiScale] of [[2560,1392,1],[2880,1704,1.5]]){
        for(const editing of [true,false]) for(const x of [100,w-100]) for(const y of [220,h-8]){
            const place={uiScale,menuArea:[x,y,w,h],cx:x,dw:w,margins:[x-580,y-500,w-x-580,h-y-464]};
            const {panel,menuHeight}=calc(derived,place,()=>430,1,editing,1);
            const half=(editing?136:84)*uiScale;
            assert.equal(menuHeight,(editing?480:332)*uiScale);
            assert.ok(x+panel.x-half>=6 && x+panel.x+half<=w-6);
            assert.ok(y+panel.y>=6 && y+panel.y+menuHeight<=h-6);
        }
    }
    assert.match(source,/\.tip\s*\{\s*zoom: var\(--reading, 1\)/);
    assert.match(source,/max-width: calc\(300px \* var\(--reading, 1\)\)/);
});

test('A drag frame changes position and preview size together without saving intermediate sizes',()=>{
    const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
    const bridge=readFileSync(new URL('../src/bridge.ts',import.meta.url),'utf8');
    const block=bridge.slice(bridge.indexOf('onPlace: (cb)'),bridge.indexOf('setOnTop: (on)'));
    const handlers={};
    const on=(name,fn)=>{handlers[name]=fn;return ()=>delete handlers[name];};
    const onPlace=new Function('on','subscribed','received',ts.transpile(
        'return ({'+block+'}).onPlace',{target:9}))(on,()=>{},0);
    const body=source.slice(source.indexOf('window.jukebox?.onPlace?.'),source.indexOf('// ── Volume label'));
    const read=new Function('window',ts.transpile(
        'let zoom=1.22,place,positioned=false,sizeDrag=null;'+body.slice(0,body.lastIndexOf(');'))+
        ';return ()=>[zoom,place.margins,positioned]',{target:9}))({jukebox:{onPlace}});
    handlers['jukebox:place']({margins:[0,0,0,0]});
    for(const size of [1.22,1.45,1.77,2.01,1.8,1.22]){
        const margins=[200,300+size*100,400,500];
        handlers['jukebox:drag-frame']({dragScale:size,margins});
        assert.deepEqual(read(),[size,margins,true]);
    }
});
