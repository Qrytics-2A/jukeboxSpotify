// Only paint a single sprite tile per frame on desktop and in the preview.
import idle from './companions.png';
import motion from './motion.png';
import watch from './watch.png';
import chase from './chase.png';
import collars from './collars.png';
import walking from './moving-collars.png';
import watching from './watch-collars.png';
import chasing from './chase-collars.png';

import petting from './petting.png';
import eating from './eating.png';
import happyMask from './petting-collars.png';
import eatingMask from './eating-collars.png';

const cache = new Map<string, HTMLImageElement>();
function load(url:string) {
	let image = cache.get(url);
	if (!image) {
		image = new Image();
		image.src = url;
		cache.set(url,image);
		void image.decode().catch(() => {});
	}
	return image;
}

type Sprite = { i:number; row:number; collar:string; reward?:number; perched?:boolean };
export function sprite(canvas:HTMLCanvasElement, options:Sprite) {
	const ctx = canvas.getContext('2d')!;
	const sheets = [idle,motion,watch,chase,petting,eating].map(load);
	const masks = options.i === 1 ? [collars,walking,watching,chasing,happyMask,eatingMask].map(load) : [];
	const preference = typeof matchMedia !== 'undefined' ? matchMedia('(prefers-reduced-motion: reduce)') : null;
	let last = -1, start = performance.now(), raf = 0, mode = '';
	function draw(now:number) {
		raf = requestAnimationFrame(draw);
		const reduced = preference?.matches;
		const action = reduced ? '' : canvas.parentElement?.dataset.moving || (options.reward ? String(options.reward) : '');
		if (mode !== action) { mode = action; start = now; last = -1; }
		const index = mode === 'watch' ? 2 : mode === 'chase' ? 3 : mode === 'walk' || mode === 'fly' ? 1 : mode ? (Number(mode)<0 ? 5 : 4) : 0;
		const period = [ [3200,2400,314][options.i], options.i === 2 ? 225 : 480,1800,360,[900,600,300][options.i],500 ][index];
		const still = !index && options.i === 2 && (options.perched || reduced);
		const frame = still || reduced ? 0 : Math.floor(Math.max(0,now-start)*16/period)%16;
		const image = sheets[index], mask = masks[index];
		if (last === frame || !image.naturalWidth || !image.complete || (mask && !mask.complete)) return;
		const tile = (source:HTMLImageElement) => ctx.drawImage(source,frame*128,(options.row + (still ? 5 : 0))*128,128,128,0,0,128,128);
		ctx.clearRect(0,0,128,128);
		if (mask && mask.naturalWidth) {
			tile(mask);
			ctx.globalCompositeOperation = 'source-in';
			ctx.fillStyle = options.collar;
			ctx.fillRect(0,0,128,128);
			ctx.globalCompositeOperation = 'destination-over';
		}
		tile(image);
		ctx.globalCompositeOperation = 'source-over';
		last = frame;
	}
	draw(start);
	return {
		update(next:Sprite) { options = next; last = -1; },
		destroy() { cancelAnimationFrame(raf); }
	};
}
