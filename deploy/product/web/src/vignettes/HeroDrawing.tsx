// The hero's one drawing: a payment's only path. Isometric line art, computed when the page is
// prerendered; its colours are the `--art-*` tokens (src/vignettes/scenes.css), so one drawing serves both themes.
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

const LABEL = "A customer's wallet pays a deposit address. A closed channel leads from the deposit address to your treasury, and nowhere else.";

/** A point `along` the path (up and to the right), `across` it (down and to the right), and `up`. */
type Point = [along: number, across: number, up: number];
const COS30 = Math.sqrt(3) / 2;
const round = (value: number) => Math.round(value * 100) / 100;
const project = ([along, across, up]: Point): [number, number] => [round((along + across) * COS30), round((across - along) / 2 - up)];
const line = (...points: Point[]) => `M${points.map((point) => project(point).join(" ")).join("L")}`;
const face = (...points: Point[]) => `${line(...points)}Z`;

interface Box { along: [number, number]; across: [number, number]; up: [number, number] }
const top = ({ along: [a, b], across: [c, d], up: [, z] }: Box) => face([a, c, z], [b, c, z], [b, d, z], [a, d, z]);
/** The face the money arrives at. */
const front = ({ along: [a], across: [c, d], up: [y, z] }: Box) => face([a, c, y], [a, d, y], [a, d, z], [a, c, z]);
/** The face along the path. */
const side = ({ along: [a, b], across: [, d], up: [y, z] }: Box) => face([a, d, y], [b, d, y], [b, d, z], [a, d, z]);

function Solid({ lime = false, ...box }: Box & { lime?: boolean }) {
  return (
    <g className={lime ? "art-lime" : "art-solid"}>
      <path d={front(box)} className="art-front" />
      <path d={side(box)} className="art-side" />
      <path d={top(box)} className="art-top" />
    </g>
  );
}

/** Things drawn flat on a face along the path, from its lower left corner. */
function OnSide({ at, children }: { at: Point; children: ReactNode }) {
  const [x, y] = project(at);
  return <g transform={`matrix(${round(COS30)} -0.5 0 1 ${x} ${y})`}>{children}</g>;
}

/** Words lying on the floor, read along the path. */
function OnFloor({ at, children }: { at: Point; children: string }) {
  const [x, y] = project(at);
  return <text transform={`matrix(${round(COS30)} -0.5 ${round(COS30)} 0.5 ${x} ${y})`}>{children}</text>;
}

function Coin({ at, className }: { at: Point; className?: string }) {
  const [x, y] = project(at);
  const [rx, ry, height] = [17, 9.8, 6];
  return (
    <g className={cn("art-lime", className)}>
      <path d={`M${x - rx} ${y - height}v${height}a${rx} ${ry} 0 0 0 ${2 * rx} 0v${-height}`} className="art-front" />
      <ellipse cx={x} cy={y - height} rx={rx} ry={ry} className="art-top" />
    </g>
  );
}

const MID = 95;
const LENGTH = 676;
const WIDTH = 216;
const WALLET: Box = { along: [30, 134], across: [40, 150], up: [0, 26] };
const FLAP: Box = { along: [30, 134], across: [40, 150], up: [26, 32] };
const ADDRESS: Box = { along: [236, 314], across: [56, 134], up: [0, 66] };
const CHANNEL: Box = { along: [314, 492], across: [66, 124], up: [0, 50] };
const TREASURY: Box = { along: [492, 642], across: [25, 165], up: [0, 84] };
const LID: Box = { along: [492, 642], across: [25, 165], up: [84, 95] };

export function HeroDrawing() {
  return (
    <svg viewBox="-4 -412 782 540" role="img" aria-label={LABEL} className="hero-drawing mx-auto block h-auto w-full max-w-[42rem] lg:max-w-none">
      <Solid along={[0, LENGTH]} across={[0, WIDTH]} up={[-16, -8]} />
      <Solid along={[0, LENGTH]} across={[0, WIDTH]} up={[-8, 0]} />
      <path d={line([134, MID, 0], [492, MID, 0])} className="art-path" />
      <Solid lime {...TREASURY} />
      <Solid lime {...LID} />
      <OnSide at={[492, 165, 0]}>
        <path d="M14 -72H136V-12H14Z" className="art-seam" />
        <circle cx="75" cy="-42" r="17" className="art-ink" /><circle cx="75" cy="-42" r="5" className="art-ink" />
        <path d="M75.0 -47.0L75.0 -66.0M79.3 -39.5L95.8 -30.0M70.7 -39.5L54.2 -30.0" className="art-ink" />
      </OnSide>
      <path d={front({ ...CHANNEL, along: [492, 492] })} className="art-slot" />
      <Coin at={[456, MID, 0]} className="art-coin art-coin-last" />
      <Coin at={[402, MID, 0]} className="art-coin" />
      <g className="art-glass"><path d={top(CHANNEL)} /><path d={side(CHANNEL)} /></g>
      <Solid {...ADDRESS} />
      <path d={face([236, 74, 0], [236, 116, 0], [236, 116, 28], [236, 74, 28])} className="art-slot" />
      <OnSide at={[275, 134, 23]}><text textAnchor="middle" className="art-code">0x</text></OnSide>
      <Coin at={[194, MID, 0]} className="art-coin" />
      <Solid {...WALLET} />
      <Solid {...FLAP} />
      <path d={face([38, 48, 32], [126, 48, 32], [126, 142, 32], [38, 142, 32])} className="art-stitch" />
      <Solid along={[66, 98]} across={[104, 154]} up={[32, 36]} />
      <Solid along={[66, 98]} across={[150, 154]} up={[8, 36]} />
      <OnSide at={[82, 154, 18]}><circle r="5" className="art-clasp" /></OnSide>
      <g className="art-label">
        <OnFloor at={[30, 200, 0]}>Wallet</OnFloor>
        <OnFloor at={[224, 200, 0]}>Deposit address</OnFloor>
        <OnFloor at={[492, 200, 0]}>Treasury</OnFloor>
      </g>
    </svg>
  );
}
