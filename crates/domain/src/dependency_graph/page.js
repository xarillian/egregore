// Traces the chain of the issue under the pointer: everything it waits on and everything that waits on it stays lit,
// and the rest of the graph fades. The bottlenecks toggle lights each issue that the next stage narrows to, with the
// issues there that wait on it, the same way. Zooms with the buttons, Ctrl and the wheel, or + - 0, and pans by
// dragging.
const svg = document.querySelector("svg.graph");
const view = document.querySelector("main");
const arrows = [...svg.querySelectorAll(".arrow")];
const issues = [...svg.querySelectorAll(".issue")];
const natural = { width: svg.width.baseVal.value, height: svg.height.baseVal.value };
// Below this the cards shrink past telling one from another, so zooming further out shows nothing new.
const MIN_ZOOM = 0.3;
const MAX_ZOOM = 4;
let zoom = 1;

function reach(start, along) {
  const seen = new Set([start]);
  const pending = [start];
  while (pending.length) {
    const key = pending.pop();
    for (const arrow of arrows) {
      const [from, to] = along(arrow.dataset);
      if (from === key && !seen.has(to)) {
        seen.add(to);
        pending.push(to);
      }
    }
  }
  return seen;
}

const upstream = (arrow) => [arrow.to, arrow.from];
const downstream = (arrow) => [arrow.from, arrow.to];

// Lights every issue in any of `chains`, and every arrow between two issues of one chain, and fades the rest.
function light(chains) {
  for (const issue of issues) issue.classList.toggle("lit", chains.some((chain) => chain.has(issue.dataset.key)));
  for (const arrow of arrows) {
    const { from, to } = arrow.dataset;
    arrow.classList.toggle("lit", chains.some((chain) => chain.has(from) && chain.has(to)));
  }
  svg.classList.add("tracing");
}

// A bottleneck lights with the issues of the next stage it holds up, since those all wait on it alone.
const heldUp = issues
  .filter((issue) => issue.classList.contains("bottleneck"))
  .map((issue) => new Set([issue.dataset.key, ...issue.dataset.holdsUp.split(" ")]));
const toggle = document.querySelector("[data-bottlenecks]");

// Returns the graph to what the bottlenecks toggle asks for once the pointer leaves an issue.
function settle() {
  if (svg.classList.contains("bottlenecks")) light(heldUp);
  else svg.classList.remove("tracing");
}

for (const issue of issues) {
  issue.addEventListener("mouseenter", () => light([reach(issue.dataset.key, upstream), reach(issue.dataset.key, downstream)]));
  issue.addEventListener("mouseleave", settle);
}

toggle?.addEventListener("click", () => {
  toggle.setAttribute("aria-pressed", String(svg.classList.toggle("bottlenecks")));
  settle();
});

// Scales the graph to `next`, keeping the point under `anchor` (the middle of the view when none) where it is.
function zoomTo(next, anchor) {
  const frame = view.getBoundingClientRect();
  const at = anchor ?? { x: frame.left + view.clientWidth / 2, y: frame.top + view.clientHeight / 2 };
  const box = svg.getBoundingClientRect();
  const point = { x: (at.x - box.left) / zoom, y: (at.y - box.top) / zoom };
  const before = zoom;
  zoom = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, next));
  svg.style.width = `${natural.width * zoom}px`;
  svg.style.height = `${natural.height * zoom}px`;
  view.scrollLeft += point.x * (zoom - before);
  view.scrollTop += point.y * (zoom - before);
}

function fit() {
  const room = Math.min((view.clientWidth - 80) / natural.width, (view.clientHeight - 48) / natural.height);
  zoomTo(Math.min(1, room));
  view.scrollTo(0, 0);
}

const steps = { in: () => zoomTo(zoom * 1.25), out: () => zoomTo(zoom / 1.25), fit };
for (const button of document.querySelectorAll("[data-zoom]")) {
  button.addEventListener("click", () => steps[button.dataset.zoom]());
}

view.addEventListener("wheel", (event) => {
  if (!event.ctrlKey && !event.metaKey) return;
  event.preventDefault();
  zoomTo(zoom * Math.exp(-event.deltaY * 0.002), { x: event.clientX, y: event.clientY });
}, { passive: false });

document.addEventListener("keydown", (event) => {
  if (event.key === "b" && !event.ctrlKey && !event.metaKey && !event.altKey) toggle?.click();
  const step = { "+": "in", "=": "in", "-": "out", 0: "fit" }[event.key];
  if (step && !event.ctrlKey && !event.metaKey && !event.altKey) steps[step]();
});

let drag = null;
view.addEventListener("pointerdown", (event) => {
  if (event.button !== 0 || event.target.closest(".issue, .controls")) return;
  drag = { x: event.clientX, y: event.clientY, left: view.scrollLeft, top: view.scrollTop };
  view.setPointerCapture(event.pointerId);
  view.classList.add("panning");
});
view.addEventListener("pointermove", (event) => {
  if (!drag) return;
  view.scrollLeft = drag.left - (event.clientX - drag.x);
  view.scrollTop = drag.top - (event.clientY - drag.y);
});
for (const end of ["pointerup", "pointercancel"]) {
  view.addEventListener(end, () => {
    drag = null;
    view.classList.remove("panning");
  });
}
