/**
 * Organic Ink-Bleed theme transition utility powered by the View Transitions API
 * and a seeded procedural SVG feTurbulence/feDisplacementMap mask.
 * Inspired by https://github.com/codemure-official/ink-bleed-theme-changer (MIT License).
 */

import '../styles/inkBleed.css';

export interface InkBleedOrigin {
    x?: number;
    y?: number;
}

export interface InkBleedOptions extends InkBleedOrigin {
    durationMs?: number;
}

interface SatelliteDrop {
    angle: number;
    distanceFactor: number;
    radiusFactor: number;
    delay: number;
}

const DEFAULT_DURATION_MS = 560;
const TRANSITION_CLASS = 'ink-bleed-transition';
const CAPTURING_CLASS = 'ink-bleed-capturing';
const MASK_VAR = '--ink-bleed-mask';
const DURATION_VAR = '--ink-bleed-duration';

let activeRafId: number | null = null;
let activeRunId = 0;

function easeOutCubic(t: number): number {
    const inv = 1 - t;
    return 1 - inv * inv * inv;
}

function clamp01(value: number): number {
    return Math.min(1, Math.max(0, value));
}

function smoothstep(edge0: number, edge1: number, x: number): number {
    const t = clamp01((x - edge0) / (edge1 - edge0));
    return t * t * (3 - 2 * t);
}

function createSeededRandom(seed: number): () => number {
    let state = (seed >>> 0) || 1;
    return () => {
        state = (state * 1664525 + 1013904223) >>> 0;
        return state / 4294967296;
    };
}

function generateSatellites(seed: number, count = 6): SatelliteDrop[] {
    const rand = createSeededRandom(seed);
    const drops: SatelliteDrop[] = [];
    for (let i = 0; i < count; i++) {
        const baseAngle = (Math.PI * 2 * i) / count;
        drops.push({
            angle: baseAngle + (rand() - 0.5) * 0.65,
            distanceFactor: 0.42 + rand() * 0.48,
            radiusFactor: 0.24 + rand() * 0.28,
            delay: 0.04 + rand() * 0.16,
        });
    }
    return drops;
}

function buildInkBleedMaskUrl(
    width: number,
    height: number,
    originX: number,
    originY: number,
    maxRadius: number,
    progress: number,
    seed: number,
    satellites: SatelliteDrop[]
): string {
    const eased = easeOutCubic(clamp01(progress));
    const currentRadius = Math.max(1, maxRadius * 1.15 * eased);

    // Ramp turbulence displacement up early, then fade cleanly to 0 before completion
    // so the viewport edges lock in at full opacity with no jagged remnants.
    const peakDisplacement = Math.min(56, Math.max(24, maxRadius * 0.048));
    const rampIn = smoothstep(0.0, 0.14, progress);
    const rampOut = 1 - smoothstep(0.8, 1.0, progress);
    const displacementScale = Number((peakDisplacement * rampIn * rampOut).toFixed(2));

    const circles: string[] = [
        `<circle cx="${originX.toFixed(1)}" cy="${originY.toFixed(1)}" r="${currentRadius.toFixed(1)}" fill="#000" />`,
    ];

    for (const drop of satellites) {
        const localProgress = clamp01((progress - drop.delay) / Math.max(0.01, 1 - drop.delay));
        if (localProgress <= 0) continue;
        const dropEased = easeOutCubic(localProgress);
        const dist = maxRadius * 0.55 * drop.distanceFactor * dropEased;
        const sx = originX + Math.cos(drop.angle) * dist;
        const sy = originY + Math.sin(drop.angle) * dist;
        const sr = Math.max(0.5, currentRadius * drop.radiusFactor * dropEased);
        circles.push(`<circle cx="${sx.toFixed(1)}" cy="${sy.toFixed(1)}" r="${sr.toFixed(1)}" fill="#000" />`);
    }

    const svg = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">`,
        `<defs>`,
        `<filter id="ib" filterUnits="userSpaceOnUse" x="0" y="0" width="${width}" height="${height}">`,
        `<feTurbulence type="fractalNoise" baseFrequency="0.014" numOctaves="3" seed="${seed}" result="n" />`,
        `<feDisplacementMap in="SourceGraphic" in2="n" scale="${displacementScale}" xChannelSelector="R" yChannelSelector="G" />`,
        `</filter>`,
        `</defs>`,
        `<g filter="url(#ib)">${circles.join('')}</g>`,
        `</svg>`,
    ].join('');

    return `url("data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}")`;
}

function clearTransitionStyles(): void {
    const root = document.documentElement;
    root.classList.remove(TRANSITION_CLASS, CAPTURING_CLASS);
    root.style.removeProperty(MASK_VAR);
    root.style.removeProperty(DURATION_VAR);
}

/**
 * Runs a theme state update wrapped in a seeded organic Ink-Bleed View Transition.
 * Falls back cleanly when reduced motion is preferred or View Transitions are unsupported.
 */
export async function runInkBleedThemeTransition(
    applyThemeChange: () => void | Promise<void>,
    options: InkBleedOptions = {}
): Promise<void> {
    if (typeof window === 'undefined' || typeof document === 'undefined') {
        await applyThemeChange();
        return;
    }

    const prefersReducedMotion =
        typeof window.matchMedia === 'function' &&
        window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    const startViewTransitionFn = (
        document as Document & {
            startViewTransition?: (cb: () => void | Promise<void>) => ViewTransition;
        }
    ).startViewTransition;

    if (prefersReducedMotion || typeof startViewTransitionFn !== 'function') {
        await applyThemeChange();
        return;
    }

    if (activeRafId !== null) {
        cancelAnimationFrame(activeRafId);
        activeRafId = null;
    }

    const runId = ++activeRunId;
    const durationMs = Math.max(200, options.durationMs ?? DEFAULT_DURATION_MS);
    const width = Math.max(1, window.innerWidth);
    const height = Math.max(1, window.innerHeight);

    const hasValidPoint =
        typeof options.x === 'number' &&
        typeof options.y === 'number' &&
        (options.x > 0 || options.y > 0);

    const originX = hasValidPoint ? Math.min(width, Math.max(0, options.x!)) : width * 0.86;
    const originY = hasValidPoint ? Math.min(height, Math.max(0, options.y!)) : 44;

    const maxRadius = Math.hypot(
        Math.max(originX, width - originX),
        Math.max(originY, height - originY)
    );

    const seed = (Math.floor(Math.random() * 900) + 100) % 9999;
    const satellites = generateSatellites(seed);

    const root = document.documentElement;
    root.classList.add(TRANSITION_CLASS, CAPTURING_CLASS);
    root.style.setProperty(DURATION_VAR, `${durationMs}ms`);
    root.style.setProperty(
        MASK_VAR,
        buildInkBleedMaskUrl(width, height, originX, originY, maxRadius, 0.02, seed, satellites)
    );

    try {
        const transition = startViewTransitionFn.call(document, () => applyThemeChange());

        transition.ready
            .then(() => {
                if (runId !== activeRunId) return;
                root.classList.remove(CAPTURING_CLASS);
                const startTime = performance.now();

                const tick = (now: number) => {
                    if (runId !== activeRunId) return;
                    const progress = clamp01((now - startTime) / durationMs);
                    root.style.setProperty(
                        MASK_VAR,
                        buildInkBleedMaskUrl(
                            width,
                            height,
                            originX,
                            originY,
                            maxRadius,
                            progress,
                            seed,
                            satellites
                        )
                    );
                    if (progress < 1) {
                        activeRafId = requestAnimationFrame(tick);
                    } else {
                        activeRafId = null;
                    }
                };

                activeRafId = requestAnimationFrame(tick);
            })
            .catch(() => {
                // View transition aborted or superseded; cleanup happens in finally.
            });

        await transition.finished.finally(() => {
            if (runId === activeRunId) {
                if (activeRafId !== null) {
                    cancelAnimationFrame(activeRafId);
                    activeRafId = null;
                }
                clearTransitionStyles();
            }
        });
    } catch {
        if (runId === activeRunId) {
            if (activeRafId !== null) {
                cancelAnimationFrame(activeRafId);
                activeRafId = null;
            }
            clearTransitionStyles();
        }
    }
}
