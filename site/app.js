// Everything here is optional: without JavaScript the page is a plain, readable document.
const root = document.documentElement;
const $ = (id) => document.getElementById(id);
const still = matchMedia("(prefers-reduced-motion: reduce)");

for (const button of document.querySelectorAll("[data-copy]")) {
  const label = button.textContent;
  button.hidden = false;
  let timer;
  button.addEventListener("click", async () => {
    const code = $(button.dataset.copy);
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = "Command copied";
    } catch {
      getSelection().selectAllChildren(code);
      button.textContent = "Use Ctrl+C";
    }
    clearTimeout(timer);
    timer = setTimeout(() => (button.textContent = label), 2000);
  });
}

const picker = document.querySelector(".picker");
if (picker) picker.hidden = false;
const themes = [...document.querySelectorAll(".theme")];
for (const button of themes) {
  button.addEventListener("click", () => {
    const name = button.dataset.themeName;
    if (name) root.dataset.theme = name;
    else delete root.dataset.theme;
    for (const other of themes) other.setAttribute("aria-pressed", String(other === button));
  });
}

const bar = document.querySelector(".playbar");
if (bar) setupPlayer(bar);

// Scrolling moves the playback bar, and the bar scrolls the page.
function setupPlayer(bar) {
  const tracks = [...document.querySelectorAll("[data-track]")];
  const seek = $("seek");
  const room = () => Math.max(1, root.scrollHeight - innerHeight);
  const jump = (top) => scrollTo({ top, behavior: "instant" });
  // Center short sections above the controls. Use the same stops in both
  // directions so a tall viewport doesn't skip a section on the way back.
  const stop = (index) => {
    const { top, height } = tracks[index].getBoundingClientRect();
    const inset = Math.max(32, (innerHeight - bar.offsetHeight - height) / 2);
    const limit = room() - (tracks.length - index - 1) * 32;
    return Math.max(0, Math.min(limit, scrollY + top - inset));
  };
  const current = () => {
    if (scrollY >= room() - 2) return tracks.length - 1;
    const next = tracks.findIndex((_, i) => stop(i) > scrollY + 2);
    if (next < 0) return tracks.length - 1;
    const previous = Math.max(0, next - 1);
    return scrollY < (stop(previous) + stop(next)) / 2 ? previous : next;
  };

  const sync = () => {
    const progress = Math.min(1, Math.max(0, scrollY / room()));
    root.style.setProperty("--progress", progress);
    if (document.activeElement !== seek || !seek.matches(":active")) seek.value = Math.round(progress * 1000);
    const name = tracks[current()].dataset.track;
    if ($("track").textContent !== name) $("track").textContent = name;
    seek.setAttribute("aria-valuetext", `${name}, ${Math.round(progress * 100)}%`);
  };

  let queued = false;
  const queue = () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; sync(); });
  };
  addEventListener("scroll", queue, { passive: true });
  addEventListener("resize", queue);

  let playing = false;
  let frame;
  const setPlaying = (on) => {
    playing = on;
    if (!on) cancelAnimationFrame(frame);
    bar.classList.toggle("playing", on);
    $("play").setAttribute("aria-label", on ? "Pause auto-scroll" : "Start auto-scroll");
  };
  const PIXELS_PER_SECOND = 170;
  const start = () => {
    if (still.matches) return;
    if (scrollY >= room() - 2) jump(0);
    setPlaying(true);
    let at = scrollY;
    let last = performance.now();
    const step = (time) => {
      if (!playing) return;
      at += ((time - last) / 1000) * PIXELS_PER_SECOND;
      last = time;
      jump(at);
      if (at >= room()) setPlaying(false);
      else frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
  };
  $("play").addEventListener("click", () => (playing ? setPlaying(false) : start()));
  for (const event of ["wheel", "touchstart", "keydown", "pointerdown"]) {
    addEventListener(event, (e) => {
      if (playing && !$("play").contains(e.target)) setPlaying(false);
    }, { passive: true });
  }

  const go = (step) => {
    setPlaying(false);
    const target = Math.min(tracks.length - 1, Math.max(0, current() + step));
    scrollTo({ top: stop(target), behavior: still.matches ? "instant" : "smooth" });
  };
  $("prev").addEventListener("click", () => go(-1));
  $("next").addEventListener("click", () => go(1));
  seek.addEventListener("input", () => {
    setPlaying(false);
    jump((seek.value / 1000) * room());
  });

  still.addEventListener("change", () => setPlaying(false));
  new ResizeObserver(queue).observe(document.body);
  bar.hidden = false;
  sync();
}
