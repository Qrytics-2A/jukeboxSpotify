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
	const body=s.slice(s.indexOf('const [left, above'),s.indexOf('let expanded =')).split('});')[0];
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

test('Opening Settings leaves the native window alone',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const block=source.slice(source.indexOf('let menuOpen ='),source.indexOf('let loginOn ='));
	const calls=[];
	const check=new Function('window','$state','$effect','expanded',ts.transpile(block.replace('$state(false)','$state(true)'),{target:9}));
	for(const expanded of [false,true]){
		check({jukebox:{menuSpace:v=>calls.push(v)}},x=>x,fn=>fn()?.(),expanded);
		assert.deepEqual(calls,expanded?[true,false]:[]);
	}
});

test('Dragging a menu past the monitor edge clamps before requesting extra space',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const block=source.slice(source.indexOf('let expanded ='),source.indexOf('let menuOpen ='));
	const run=new Function('$state','place','editing','menuHeight','panel',
		ts.transpile('let moved=null;'+block+';return {grab,slide,state:()=>({moved,expanded})}',{target:9}));
	const pointer={isPrimary:true,button:0,buttons:1,pointerId:1,screenX:100,screenY:100,
		currentTarget:{setPointerCapture(){},hasPointerCapture(){return true}}};
	for(const [editing,h,half] of [[true,480,136],[false,268,84]]){
		const api=run(x=>x,{menuArea:[300,600,1920,1040]},editing,h,{x:0,y:-h});
		api.grab(pointer);
		api.slide({...pointer,buttons:0,screenX:5000});
		api.slide({...pointer,pointerId:2,screenX:5000});
		assert.equal(api.state().moved,null);
		api.slide({...pointer,screenX:-5000});
		assert.equal(api.state().moved.x,half+6-300);
		assert.equal(api.state().expanded,false);
		api.slide({...pointer,screenX:5000});
		assert.equal(api.state().moved.x,1920-300-half-6);
		assert.equal(api.state().expanded,true);
	}
});

test('Appearance tabs retain their anchor while the box crosses the midpoint',()=>{
	const source=readFileSync(new URL('../src/App.svelte',import.meta.url),'utf8');
	const layout=source.slice(source.indexOf('const menuShift ='),source.indexOf('let expanded ='));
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
