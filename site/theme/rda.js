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
