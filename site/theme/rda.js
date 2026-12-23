// Turn the book title into a link home with the rda mark in front of it.
(function () {
  var title = document.querySelector(".menu-title");
  if (!title || title.querySelector(".rda-home")) return;
  var link = document.createElement("a");
  link.className = "rda-home";
  link.href = "/";
  link.innerHTML = '<img src="/brand/mark-flat.svg" alt="">';
  link.appendChild(document.createTextNode(title.textContent));
  title.textContent = "";
  title.appendChild(link);
})();

// The version menu and the banner on guides that are not the latest release.
//
// /versions.json (written by site/build.py) lists the release lines. The
// guide of a page is read from its address: /guide/ is the latest release
// (main before the first release), /v/X.Y/guide/ a release line and
// /dev/guide/ main.
(function () {
  var match = location.pathname.match(/^\/(?:v\/(\d+\.\d+)\/|(dev)\/)?guide\/(.*)$/);
  if (!match) return;
  var line = match[1] || null;
  var dev = !!match[2];
  var page = match[3];

  function guideOf(target) {
    if (target === "dev") return "/dev/guide/";
    if (target === "latest") return "/guide/";
    return "/v/" + target + "/guide/";
  }

  // Opens the same page in another guide, or that guide's start page if the
  // page does not exist there.
  function open(target) {
    var url = guideOf(target) + page + location.hash;
    fetch(url, { method: "HEAD" }).then(function (response) {
      location.href = response.ok ? url : guideOf(target);
    }, function () {
      location.href = guideOf(target);
    });
  }

  function link(text, target) {
    var a = document.createElement("a");
    a.textContent = text;
    a.href = guideOf(target) + page;
    a.addEventListener("click", function (event) {
      event.preventDefault();
      open(target);
    });
    return a;
  }

  function banner(parts) {
    var main = document.querySelector("main");
    if (!main) return;
    var box = document.createElement("div");
    box.className = "rda-banner";
    parts.forEach(function (part) {
      box.appendChild(typeof part === "string" ? document.createTextNode(part) : part);
    });
    main.insertBefore(box, main.firstChild);
  }

  fetch("/versions.json").then(function (response) {
    return response.ok ? response.json() : null;
  }).then(function (versions) {
    if (!versions) return;
    var latest = versions.latest;
    // The menu has one entry for each release line and shows its newest
    // release, such as 0.1.2 for the line 0.1.
    function versionOf(name) {
      var entry = versions.lines.filter(function (l) { return l.line === name; })[0];
      return entry && entry.version || name;
    }

    if (dev && latest) {
      banner(["This guide describes main, the development version. ",
               link("Read it for " + versionOf(latest) + ", the latest release.", "latest")]);
    } else if (dev || (!line && !latest)) {
      banner(["rda is not released yet: this guide describes main and may still change."]);
    } else if (line) {
      var entry = versions.lines.filter(function (l) { return l.line === line; })[0];
      if (entry && !entry.released) {
        banner(["rda " + line + " is not released yet: this guide describes main."]);
      } else if (latest && line !== latest) {
        banner(["This guide is for rda " + line + ". ",
                link("The latest release is " + versionOf(latest) + ".", "latest")]);
      }
    }

    var buttons = document.querySelector(".right-buttons");
    if (!buttons) return;
    var select = document.createElement("select");
    select.className = "rda-versions";
    select.setAttribute("aria-label", "Version of the guide");
    function option(value, text, selected) {
      var o = document.createElement("option");
      o.value = value;
      o.textContent = text;
      o.selected = selected;
      select.appendChild(o);
    }
    if (latest) option("latest", versionOf(latest) + " (latest)", !line && !dev);
    versions.lines.forEach(function (l) {
      if (l.line === latest) return;
      option(l.line, l.released ? versionOf(l.line) : l.line + " (unreleased)", line === l.line);
    });
    if (latest && line === latest) select.value = "latest";
    option("dev", "main (development)", dev || (!line && !latest));
    select.addEventListener("change", function () { open(select.value); });
    buttons.insertBefore(select, buttons.firstChild);
  });
})();

// Sections that moved to another page: moved.json (written by site/build.py
// from docs/guide/guide.toml) lists them by page.
(function () {
  var match = location.pathname.match(/^(\/(?:v\/\d+\.\d+\/|dev\/)?guide\/)(.*)$/);
  if (!match) return;

  function follow() {
    var section = decodeURIComponent(location.hash.slice(1));
    if (!section || document.getElementById(section)) return;
    fetch(match[1] + "moved.json").then(function (response) {
      return response.ok ? response.json() : null;
    }).then(function (moved) {
      var page = moved && moved[match[2]];
      if (page && Object.hasOwn(page, section)) location.replace(match[1] + page[section]);
    });
  }

  follow();
  window.addEventListener("hashchange", follow);
})();

// A click on the name of a menu group opens or closes it, like its arrow.
document.addEventListener("click", function (event) {
  var item = event.target.closest(".sidebar li.chapter-item");
  if (!item || event.target.closest("a, button")) return;
  var toggle = item.querySelector(".chapter-fold-toggle");
  if (toggle && toggle.closest("li.chapter-item") === item) toggle.click();
});
