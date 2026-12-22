"use strict";

const root = document.documentElement;
const select = selector => document.querySelector(selector);
const all = selector => document.querySelectorAll(selector);
const scheme = matchMedia("(prefers-color-scheme: dark)");

function remember(key, value) {
  try {
    if (value) localStorage.setItem("sqarvo-" + key, value);
    return localStorage.getItem("sqarvo-" + key);
  } catch {
    return null; // Keep the controls usable when storage is disabled.
  }
}

let language = remember("language") || (navigator.language.startsWith("zh") ? "zh-CN" : "en");
let theme = remember("theme");
const translate = (en, zh) => language === "zh-CN" ? zh : en;

for (let i = 0; i < 10; i++) {
  const wave = document.createElementNS("http://www.w3.org/2000/svg", "path");
  wave.setAttribute("vector-effect", "non-scaling-stroke");
  wave.setAttribute("opacity", 1 - i * 0.055);
  wave.setAttribute("d", `M-30 ${20+i*28} C ${204-i*13} ${80+i*22} ${85-i*11} ${260+i*18}
    ${270-i*13} ${360+i*15} S 400 501 500 576`);
  select("#waves").append(wave);
}

all("[data-cn]").forEach(el => el.dataset.en = el.textContent);
all("[data-label]").forEach(el => el.dataset.original = el.getAttribute("aria-label"));
all("[data-alt]").forEach(el => el.dataset.original = el.alt);

function apply() {
  const mode = theme || (scheme.matches ? "dark" : "light");
  root.dataset.theme = mode;
  root.lang = language;
  select("#language span").textContent = translate("EN", "中文");
  select("#theme").setAttribute("aria-pressed", mode === "dark");
  all("[data-cn]").forEach(el => el.textContent = translate(el.dataset.en, el.dataset.cn));
  all("[data-label]").forEach(el => {
    el.setAttribute("aria-label", translate(el.dataset.original, el.dataset.label));
  });
  all(".shot img").forEach(img => {
    img.alt = translate(img.dataset.original, img.dataset.alt);
    img.src = img.getAttribute("data-" + translate("en", "zh") + "-" + mode);
  });
  all("[role=status]").forEach(el => el.textContent = "");
}

select("#language").onclick = () => {
  language = translate("zh-CN", "en");
  remember("language", language);
  apply();
};
select("#theme").onclick = () => {
  theme = root.dataset.theme === "dark" ? "light" : "dark";
  remember("theme", theme);
  apply();
};
scheme.addEventListener("change", () => {
  if (!theme) apply();
});
apply();

const menu = select("#menu");
const nav = select("nav");
function toggleMenu(open) {
  nav.classList.toggle("open", open);
  menu.setAttribute("aria-expanded", open);
}
menu.onclick = () => {
  const open = !nav.classList.contains("open");
  toggleMenu(open);
  if (open) nav.querySelector("a").focus();
};
document.addEventListener("click", event => {
  if (!menu.contains(event.target)) toggleMenu(false);
});
document.addEventListener("keydown", event => {
  if (event.key === "Escape" && nav.classList.contains("open")) {
    toggleMenu(false);
    menu.focus();
  }
});
nav.addEventListener("focusout", event => {
  if (!nav.contains(event.relatedTarget) && event.relatedTarget !== menu) toggleMenu(false);
});

const dialog = select("dialog");
const viewport = select("#viewport");
function zoom(enabled) {
  viewport.classList.toggle("zoomed", enabled);
  select("#zoom").disabled = enabled;
  select("#reset").disabled = !enabled;
  viewport.scrollTo((viewport.scrollWidth - viewport.clientWidth) / 2,
                    (viewport.scrollHeight - viewport.clientHeight) / 2);
  if (enabled) viewport.focus();
}
all(".shot").forEach(button => {
  button.onclick = () => {
    const source = button.querySelector("img");
    const image = viewport.querySelector("img");
    image.src = source.src;
    image.alt = source.alt;
    dialog.showModal();
    zoom(false);
  };
});
select("#zoom").onclick = () => zoom(true);
select("#reset").onclick = () => {
  zoom(false);
  select("#zoom").focus();
};
select("#close").onclick = () => dialog.close();

all(".command button").forEach(button => {
  button.onclick = async () => {
    const code = button.previousElementSibling;
    const status = button.closest("article").querySelector("[role=status]");
    try {
      await navigator.clipboard.writeText(code.textContent);
      status.textContent = translate("Copied", "已复制");
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      status.textContent = translate("Copy the selected command manually.", "请手动复制选中的命令。");
    }
  };
});
