// Local line icons share a 24-unit grid. Icons are decorative. Their buttons
// carry visible labels or accessible names in the markup.
(() => {
  "use strict";
  const paths = {
    up: "m6 15 6-6 6 6",
    down: "m6 9 6 6 6-6",
    right: "m9 6 6 6-6 6",
    arrow: "M4 12h16m-7-7 7 7-7 7",
    close: "M6 6l12 12M6 18 18 6",
    plus: "M5 12h14M12 5v14",
    check: "m4 12 5 5L20 6",
    play: "M5 4q0-2.6 2.4-1.2l13.1 8q2 1.2 0 2.4l-13.1 8Q5 22.6 5 20Z",
    stop: "M5 4h14q1 0 1 1v14q0 1-1 1H5q-1 0-1-1V5q0-1 1-1Z",
    pause: "M5 4h5v16H5zm9 0h5v16h-5z",
    clock: "M21.4 12a9.4 9.4 0 1 1-18.8 0 9.4 9.4 0 1 1 18.8 0M12 6v6l4 2",
    activity: "M3 18V6m0 12h18M6.5 14l4.25-4.5L14 12l6-7m-4 0h4v4",
    pulse: "M1.5 12H6l3.5-9 5 18 3-9h5",
    display: "M4 4h16q2 0 2 2v9q0 2-2 2H4q-2 0-2-2V6q0-2 2-2ZM8 21h8m-4-4v4",
    image: "M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2ZM3 17l5-5 4 4 5-6 4 5M11 8a1.5 1.5 0 1 1-3 0 1.5 1.5 0 1 1 3 0",
    world: "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0ZM2 12h20M12 2c-5 4-5 16 0 20 5-4 5-16 0-20",
    sound: "M3 9h4l5-4v14l-5-4H3zM16 8q3 4 0 8m3-11q6 7 0 14",
    chip: "M6 4h12q2 0 2 2v12q0 2-2 2H6q-2 0-2-2V6q0-2 2-2ZM9 9h6v6H9zM9 2v2m6-2v2M9 20v2m6-2v2M2 9h2m-2 6h2m16-6h2m-2 6h2",
    sparkle: "M10 2q1.6 7.4 8 9-6.4 1.6-8 9-1.6-7.4-8-9 6.4-1.6 8-9ZM19 2v5m-2.5-2.5h5M19 16v6m-3-3h6",
    palette: "M12 2a10 10 0 0 0 0 20c2 0 2.8-1.65 1.65-3.32-1.23-1.85-.12-3.68 2.09-3.68H18c2.55 0 4-1.8 4-4.18C22 5.8 17.53 2 12 2ZM6.4 12.6h.1M8.1 8.4h.1M12.3 6.4h.1M17 8.5h.1",
    tune: "M3 7h4m5 0h9M3 17h9m5 0h4M12 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0ZM17 17a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0Z",
    folder: "M2 6q0-2 2-2h5l2.5 2.5H20q2 0 2 2V18q0 2-2 2H4q-2 0-2-2ZM2 10h20",
    box: "m12 2 9 5v10l-9 5-9-5V7l9-5Zm0 10 9-5M3 7l9 5v10M7.5 4.5l9 5",
    terminal: "M4 4h16q2 0 2 2v12q0 2-2 2H4q-2 0-2-2V6q0-2 2-2ZM6 9l3 3-3 3m6 0h5",
    keyboard: "M4 5h16q2 0 2 2v10q0 2-2 2H4q-2 0-2-2V7q0-2 2-2ZM6 9h.1M10 9h.1M14 9h.1M18 9h.1M6 12h.1M10 12h.1M14 12h.1M18 12h.1M8 15h8",
    mouse: "M5 9a7 7 0 0 1 14 0v6a7 7 0 0 1-14 0ZM12 6v4",
    camera: "M4 7h3l2-3h6l2 3h3q2 0 2 2v9q0 2-2 2H4q-2 0-2-2V9q0-2 2-2ZM16 13a4 4 0 1 1-8 0 4 4 0 1 1 8 0",
    drive: "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0ZM3 10q9-3 18 0M2 12q8 0 8 9m4 0q0-9 8-9m-9 1a1 1 0 1 1-2 0 1 1 0 1 1 2 0",
    backup: "M3 4v5h5M3 9a9.4 9.4 0 1 1 .5 7M12 7v5l3.5 2",
    save: "M3 5q0-2 2-2h11l5 5v11q0 2-2 2H5q-2 0-2-2ZM7 3v6h9V3M7 21v-7h10v7",
    import: "M12 3v12m-5-5 5 5 5-5M3 15v4q0 2 2 2h14q2 0 2-2v-4",
    layers: "M12 2 2 7l10 5 10-5L12 2ZM2 12l10 5 10-5M2 17l10 5 10-5",
    bookmark: "M5 21V5q0-2 2-2h10q2 0 2 2v16l-7-5-7 5Z",
    info: "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0ZM12 8h.01M11 11h1v6",
    shield: "m12 2 8.4 3v6.2c0 5.2-4 8.6-8.4 10.8-4.4-2.2-8.4-5.6-8.4-10.8V5ZM8 12l3 3 5-6",
    refresh: "M21 4v6h-6m6 0A9 9 0 0 0 4 8m-1 12v-6h6m-6 0a9 9 0 0 0 17 2",
    reset: "M3 4v6h6m-6 0a9 9 0 1 1 .7 6",
    search: "M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0ZM16 16l5 5",
    user: "M16 7a4 4 0 1 1-8 0 4 4 0 1 1 8 0ZM4 21c0-9 16-9 16 0",
  };
  window.solsticeIcon = function icon(name) {
    const style = ["play","pause","stop"].includes(name) ? 'fill="currentColor"' :
      'fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"';
    return `<svg class="glyph" viewBox="0 0 24 24" aria-hidden="true" ${style}><path d="${paths[name] || ""}"/></svg>`;
  };
  for (const element of document.querySelectorAll("[data-icon]")) {
    element.innerHTML=window.solsticeIcon(element.dataset.icon);
  }
})();

