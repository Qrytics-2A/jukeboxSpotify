// Coordinates are relative to a jukebox width. Keep motion independent of
// desktop DPI, box size and the extra headroom in the transparent window.
type Ground = { i: number; onRight: boolean; pair: boolean; outer: boolean; start?: number; duration?: number; chase?: boolean; reverse?: boolean };
const reduced = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;
const smooth = (x: number) => x * x * (3 - 2 * x);
const mix = (a: number, b: number, t: number) => a + (b - a) * t;

// The box's vertical edge spans 16 of 32 projected units. For a 128px
// frame, width relative to the box is 4 * entity scale / (zoom * cos 12°).
// Zoom differs for walking because the horizontal pose needs more width.
export function seat(p: Ground) {
	const scale = p.pair ? 0.69 : 1;
	const size = (p.i ? 0.73 : 0.564) * scale;
	const distance = 0.44 + size / 2 + (p.pair && p.outer ? 0.42 : 0);
	return { x: 0.5 + (p.onRight ? distance : -distance), scale };
}

function position(node: HTMLElement, x: number, bottom: number, width: number, mirror: boolean) {
	if (node.classList?.contains('miniPet')) {
		node.style.transform = 'translate3d(' + ((x-0.5)*100) + '%, ' + (-bottom*100) + '%, 0) scale(' + (mirror ? -width : width) + ',' + width + ')';
		return;
	}
	node.style.left = x * 100 + '%';
	node.style.bottom = 'calc(var(--size) * ' + bottom + ')';
	node.style.width = width * 100 + '%';
	node.style.transform = 'translateX(-50%) scaleX(' + (mirror ? -1 : 1) + ')';
}

export function walk(node: HTMLElement, initial: Ground) {
	let config = initial;
	let target = seat(initial);
	let { x, scale } = target;
	const wolf = initial.i === 1;
	let frame = 0;
	function sit() {
		frame = 0;
		node.style.zIndex = '';
		if (config.start && !reduced()) node.dataset.moving = 'watch';
		else delete node.dataset.moving;
		x = target.x;
		scale = target.scale;
		position(node, x, 0.01, (wolf ? 0.73 : 0.564) * scale, (x > 0.5) !== wolf);
	}
	// Let the bird get clear before the chase. Opposite starting angles
	// put one animal behind the block while the other crosses in front.
	function react() {
		cancelAnimationFrame(frame);
		const start = config.start ?? 0;
		const duration = config.duration ?? 4000;
		if (!start || !config.chase || reduced()) return sit();
		const initialX = x;
		const direction = (config.reverse ? -1 : 1) * (config.onRight ? 1 : -1);
		function lap(now: number) {
			const t = Math.max(0, (now - start) / duration);
			if (t >= 0.89 || reduced()) return sit();
			if (t < 0.12 && initialX === target.x) {
				sit();
			} else {
				const progress = Math.max(0, (t - 0.12) / 0.77);
				const angle = 2 * Math.PI * (0.72 * progress + 0.28 * smooth(progress));
				const prev = x;
				const depth = Math.sin(angle) * direction;
				const nextX = 0.5 + (target.x - 0.5) * Math.cos(angle);
				x = mix(initialX, nextX, smooth(Math.min(1, t / 0.18)));
				node.dataset.moving = 'chase';
				node.style.zIndex = depth < 0 ? '-1' : '1';
				const width = (wolf ? 1.048 : 0.948) * (0.91 + 0.08 * depth);
				position(node, x, -0.045 - depth * (depth < 0 ? 0.54 : 0.24), width, (x > prev) === wolf);
			}
			frame = requestAnimationFrame(lap);
		}
		frame = requestAnimationFrame(lap);
	}
	sit();
	if (initial.start) react();
	return {
		update(next: Ground) {
			const restart = next.start !== config.start;
			const stopChase = config.chase && !next.chase && node.dataset.moving === 'chase';
			config = next;
			const dest = seat(next);
			if (!stopChase && dest.x === target.x && dest.scale === target.scale) {
				if (restart && node.dataset.moving !== 'walk') react();
				return;
			}
			target = dest;
			cancelAnimationFrame(frame);
			if (reduced()) return sit();
			const from = x, size = scale, start = performance.now();
			const duration = Math.max(350, Math.abs(dest.x - from) * 720);
			const movingRight = dest.x > from;
			node.style.zIndex = wolf ? '-1' : '1';
			node.dataset.moving = 'walk';
			function step(now: number) {
				const t = Math.max(0, (now - start) / duration);
				if (t >= 1 || reduced()) return sit();
				const progress = 0.7 * t + 0.3 * smooth(t);
				x = mix(from, dest.x, progress);
				scale = mix(size, dest.scale, progress);
				// Follow opposite sides of the footprint, with the wolf behind the cabinet.
				const arc = Math.sin(Math.PI * t);
				const lane = wolf ? -0.62 : 0.23;
				position(node, x, -0.056 - lane * arc, (wolf ? 1.048 - 0.15 * arc : 0.948) * scale, movingRight === wolf);
				frame = requestAnimationFrame(step);
			}
			frame = requestAnimationFrame(step);
		},
		destroy() { cancelAnimationFrame(frame); }
	};
}

type Perch = { left: boolean; start: number; duration: number; room: number; leftRoom: number; rightRoom: number };
export function fly(node: HTMLElement, initial: Perch) {
	let config = initial;
	let x = initial.left ? 0.24 : 0.76;
	let lift = 0, frame = 0;
	function draw(airborne: boolean, mirror: boolean) {
		// Headroom matters near the taskbar or a screen's upper edge.
		const size = Math.min(0.584, Math.max(0.29, (config.room - 0.81) / 0.79));
		const height = Math.min(lift, Math.max(0, config.room - 0.81 - size * 0.79));
		position(node, x, 0.753 - size * 0.155 + height, size, mirror);
		if (airborne) node.dataset.moving = 'fly';
		else delete node.dataset.moving;
	}
	function land() {
		x = config.left ? 0.24 : 0.76;
		lift = 0;
		frame = 0;
		draw(false, config.left);
	}
	function launch() {
		cancelAnimationFrame(frame);
		if (reduced()) return land();
		const from = x, altitude = lift, start = performance.now();
		const record = config.start > 0;
		const duration = record ? config.duration - (start - config.start) : 850;
		if (duration < 100) return land();
		const dest = config.left ? 0.24 : 0.76;
		function step(now: number) {
			const t = Math.max(0, (now - start) / duration);
			if (t >= 1 || reduced()) return land();
			const prev = x;
			const envelope = smooth(Math.min(1, t * 5, (1 - t) * 5));
			const side = config.left ? -1 : 1;
			const angle = 2 * Math.PI * t;
			const orbit = 0.5 + side * 0.72 * Math.cos(angle);
			const travel = mix(from, dest, smooth(t));
			const wanted = record ? mix(travel, orbit, envelope) : travel;
			x = Math.max(0.5 - config.leftRoom + 0.27, Math.min(0.5 + config.rightRoom - 0.27, wanted));
			lift = mix(altitude, 0, smooth(t)) * (1 - envelope) +
				envelope * (record ? 0.83 + 0.16 * Math.sin(angle) : 0.48);
			draw(true, x > prev);
			frame = requestAnimationFrame(step);
		}
		frame = requestAnimationFrame(step);
	}
	land();
	if (initial.start) launch();
	return {
		update(next: Perch) {
			const previous = config;
			config = next;
			if (next.start !== previous.start || next.left !== previous.left) {
				if (!next.start && previous.start) { cancelAnimationFrame(frame); land(); }
				else launch();
			} else if (!frame) land();
		},
		destroy() { cancelAnimationFrame(frame); }
	};
}
