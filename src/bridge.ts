/**
 * The desktop bridge: `window.jukebox`, backed by the Rust side (Tauri). It has the same shape the Electron preload
 * had (`JukeboxBridge` in types.ts), so App.svelte is unchanged and the jukebox looks and behaves the same.
 *
 * One thing differs. Electron kept delivering mouse moves to the page while the window was click-through, so the
 * page noticed the pointer arriving over the jukebox and switched the window to interactive itself. A click-through
 * Tauri window receives nothing, so Rust watches the cursor and sends its position (`jukebox:cursor`, in the
 * window's own CSS pixels); this file works out whether that point is over something that takes the mouse, and
 * flips the window interactive. Once it is interactive, the page's own pointerenter / pointerleave take over again.
 *
 * In a plain browser (no Tauri) nothing is installed, and App.svelte shows its demo.
 */
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { JukeboxBridge, SpotifyState } from './types';

/** Subscribes to a Rust event; the returned function unsubscribes (even if it is called before listen() resolves). */
function on<T>(event: string, cb: (payload: T) => void, afterListen?: () => void): () => void {
	let off: (() => void) | null = null;
	let gone = false;
	void listen<T>(event, (e) => cb(e.payload)).then((fn) => {
		if (gone) fn();
		else off = fn;
		afterListen?.();
	});
	return () => {
		gone = true;
		off?.();
	};
}

const send = (cmd: string, args?: Record<string, unknown>) => {
	void invoke(cmd, args).catch(() => {});
};

/** Is this element something the user can press? Everything else on the page is empty space the click passes through. */
function takesMouse(el: Element | null): boolean {
	for (let n: Element | null = el; n && n !== document.body && n !== document.documentElement; n = n.parentElement) {
		if (n.id === 'app') return false;
		if (getComputedStyle(n).pointerEvents === 'none') return false;
		if (
			n instanceof HTMLButtonElement ||
			n.getAttribute('role') === 'slider' ||
			n.getAttribute('role') === 'button' ||
			n.getAttribute('role') === 'dialog' ||
			n.classList.contains('block')
		) {
			return true;
		}
	}
	return false;
}

/**
 * Hover without native mouse events. macOS delivers no mouse moves to a window that is not the active one, so the
 * system WebKit never applied `:hover` (the buttons stayed hidden) or fired `pointerenter` (no "Now playing") until the
 * jukebox had been clicked. Electron's Chromium did not have that limit. Rust sees the pointer regardless and sends its
 * position; from that this file (1) copies every `:hover` CSS rule as a `.hov` twin, inserted right after the
 * original so the cascade order is unchanged, (2) puts `.hov` on the element under the pointer and its ancestors, the
 * same chain `:hover` would match, and (3) fires the `pointerenter` / `pointerleave` events the page listens to.
 */
const mirrored = new WeakSet<CSSStyleSheet>();
function mirrorHoverRules() {
	const twin = (r: CSSRule) => (r as CSSStyleRule).cssText.replace(/:hover/g, '.hov');
	const walk = (rules: CSSRuleList, insertAt: (css: string, i: number) => void) => {
		for (let i = rules.length - 1; i >= 0; i--) {
			const r = rules[i];
			if (r instanceof CSSStyleRule) {
				if (r.selectorText.includes(':hover')) insertAt(twin(r), i + 1);
			} else if (r instanceof CSSMediaRule || r instanceof CSSSupportsRule) {
				walk(r.cssRules, (css, j) => r.insertRule(css, j));
			}
		}
	};
	// Stylesheets arrive late (the bundler adds them as it loads), so this runs on the first pointer position and
	// again whenever a new sheet has appeared. Each sheet is only done once.
	for (const sheet of Array.from(document.styleSheets)) {
		if (mirrored.has(sheet)) continue;
		try {
			walk(sheet.cssRules, (css, i) => sheet.insertRule(css, i));
			mirrored.add(sheet);
		} catch {
			// a stylesheet from another origin cannot be read; none of ours are
		}
	}
}

let hovered: Element[] = [];
function setHovered(el: Element | null) {
	const chain: Element[] = [];
	for (let n = el; n && n !== document.documentElement; n = n.parentElement) chain.push(n);
	const now = new Set(chain);
	const was = new Set(hovered);
	for (const n of hovered) {
		if (!now.has(n)) {
			n.classList.remove('hov');
			n.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse' }));
		}
	}
	for (const n of [...chain].reverse()) {
		if (!was.has(n)) {
			n.classList.add('hov');
			n.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
		}
	}
	hovered = chain;
}

function install() {
	// Styles that only the desktop WebKit window needs (see the end of app.css).
	document.documentElement.classList.add('tauri');
	let interactive = false;
    let debug=false, dragId=0, received=0, pointer=-1;
    void invoke<boolean>('trace_enabled').then(on=>debug=on);
    let trace: null | { id:number; rows:unknown[]; start:number }=null;
    function sample(event:string) {
        if (!trace || trace.rows.length>=4000) return;
        const stage=document.querySelector('.stage')?.getBoundingClientRect();
        const block=document.querySelector('.block');
        const b=block?.getBoundingClientRect();
        trace.rows.push({ms:Date.now(),t:performance.now(),event,received,
            viewport:[innerWidth,innerHeight],dpi:devicePixelRatio,stage:[stage?.x,stage?.y],
            block:[b?.x,b?.y,b?.width,b?.height],capture:block?.hasPointerCapture(pointer)});
    }
    function finishTrace(reason:string) {
        if (!trace) return;
        sample(reason);
        send('trace_layout',{id:trace.id,rows:trace.rows});
        trace=null;
    }
    function beginTrace(){
        if (!debug || ++dragId>6) return;
        finishTrace('next');
        received=0;
        const id=dragId;
        trace={id,rows:[],start:performance.now()};
        sample('begin');
        const frame=()=>{
            if(trace?.id!==id)return;
            if(performance.now()-trace.start>15000) return finishTrace('timeout');
            sample('paint');
            requestAnimationFrame(frame);
        };
        requestAnimationFrame(frame);
    }
    window.addEventListener('pointerdown',e=>{pointer=e.pointerId},true);
    for(const type of ['lostpointercapture','pointerup','pointercancel','blur','resize']){
        window.addEventListener(type,()=>sample(type),true);
    }
	const held = new Set<number>(); // buttons currently down on the page: never go click-through in the middle of a press or drag
	const set = (on: boolean) => {
		if (on === interactive) return;
		interactive = on;
		send('set_interactive', { on });
	};

	window.addEventListener('pointerdown', e => held.add(e.pointerId), true);
	const release = (e: PointerEvent) => {
		if (held.delete(e.pointerId) && !held.size) requestAnimationFrame(() => refresh());
	};
	window.addEventListener('lostpointercapture', release, true);
	window.addEventListener('blur', () => {
		held.clear();
		requestAnimationFrame(refresh);
	});
	window.addEventListener('pointerup', release, true);
	window.addEventListener('pointercancel', release, true);

	// What the pointer feed last decided. The page's own pointerenter / pointerleave handlers also call
	// setInteractive, and moving from the cube onto a button makes them say "off" for an instant, which flickered the
	// window between click-through and interactive; while the feed says the pointer is on something pressable, "off"
	// from the page is ignored.
	let feedTakes = false;
	let point = { x: 0, y: 0, inside: false };
	let queued = false;
	function scheduleRefresh() {
		if (queued) return;
		queued = true;
		requestAnimationFrame(() => { queued = false; refresh(); });
	}
	function refresh() {
		const { x, y, inside } = point;
		if (held.size) return; // mid-press or mid-drag: the page has the pointer captured
		mirrorHoverRules();
		const el = inside ? document.elementFromPoint(x, y) : null;
		feedTakes = inside && takesMouse(el);
		setHovered(el?.closest('.menu') ?? el);
		set(feedTakes);
	}
	on<typeof point>('jukebox:cursor', next => {
		point = next;
		scheduleRefresh();
	});

	// Request initial state only after all three subscriptions are live.
	let subscriptions = 0;
	const subscribed = () => { if (++subscriptions === 3) send('ready'); };
	const bridge: JukeboxBridge = {
		layoutReady: () => send('layout_ready'),
		onState(cb: (s: SpotifyState) => void) {
			// Listen first, then ask for the current state, so nothing is missed in between.
			return on<SpotifyState>('jukebox:state', cb, subscribed);
		},
		control: (cmd) => send('control', { cmd }),
		setVolume: (v) => send('set_volume', { v }),
		focusSpotify: () => send('control', { cmd: 'focus' }),
		minimize: () => send('minimize'),
		setInteractive: (on) => {
			if (!on && (feedTakes || held.size)) return;
			set(!!on);
		},
		onPrefs: (cb) => on('jukebox:prefs', cb, subscribed),
		onPlace: (cb) => {
            let latest: Parameters<typeof cb>[0] | undefined;
            type DragFrame = { dragScale: number; uiScale: number; menuArea: number[]; margins: number[]; leftRoom: number; rightRoom: number };
            const stopFrame = on<DragFrame>('jukebox:drag-frame', frame => {
                received++;
                if (latest) cb({ ...latest, ...frame });
            });
            const stopPlace = on<Parameters<typeof cb>[0]>('jukebox:place', p => {
                latest = p;
                cb(p);
            }, subscribed);
            return () => { stopFrame(); stopPlace(); };
        },
		setOnTop: (on) => send('set_on_top_cmd', { on: !!on }),
		log: (...a) => send('log_line', { text: a.map((p) => (typeof p === 'string' ? p : JSON.stringify(p))).join(' ') }),
		setLogin: (on) => send('set_login_cmd', { on: !!on }),
		setSize: (scale, final) => send('set_size', { scale, fin: !!final }),
		playClick: (volume) => invoke<boolean>('play_click', { volume }),
		setClickSounds: (on) => send('set_click_sounds', { on: !!on }),
		quit: () => send('quit'),
		dragStart: (gx, gy) => { beginTrace(); send('drag_start', { gx, gy }); },
		dragMove: () => {}, // Rust follows the pointer itself (see drag_start in lib.rs)
		dragEnd: () => {
            const id=trace?.id;
            sample('end');
            send('drag_end');
            if(id) setTimeout(()=>{if(trace?.id===id) finishTrace('settled')},350);
        }
	};
	window.jukebox = bridge;
}

if ('__TAURI_INTERNALS__' in window) install();
