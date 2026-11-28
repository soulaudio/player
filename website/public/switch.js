// Two small jobs: point the Download button at the platform this machine runs
// (with the menu as an override), and copy the install command.
//
// Adding `.js` to <html> is what swaps the plain three-link fallback for the
// Download button and its menu, so with JavaScript off the page still shows
// every download and the command, just without the switcher.
//
// This lives in public/ rather than in the page so it is served as its own
// file, which keeps the Content-Security-Policy at `script-src 'self'` with no
// inline-script exception. The per-platform data (url, label, icon) is read
// straight off the menu the page already rendered, so none of it is repeated
// here.
(function () {
  document.documentElement.classList.add('js');

  var split = document.querySelector('.split');
  if (split) {
    var dl = document.getElementById('dl');
    var dlIcon = dl.querySelector('.dl-icon');
    var dlLabel = dl.querySelector('.dl-label');
    var cmd = document.getElementById('dl-cmd');
    var toggle = split.querySelector('.split-toggle');
    var menu = split.querySelector('.menu');
    var items = Array.prototype.slice.call(menu.querySelectorAll('[role="menuitemradio"]'));

    function detect() {
      var data = navigator.userAgentData;
      var platform = (data && data.platform) || navigator.platform || '';
      var haystack = platform + ' ' + navigator.userAgent;
      if (/Win/i.test(haystack)) return 'windows';
      // Mac before Linux: iPadOS reports a Mac platform, and either way the
      // macOS download is the closer answer.
      if (/Mac|iPhone|iPad|iPod/i.test(haystack)) return 'macos';
      return 'linux';
    }

    function select(os) {
      var chosen = items.filter(function (item) {
        return item.getAttribute('data-os') === os;
      })[0] || items[0];

      items.forEach(function (item) {
        item.setAttribute('aria-checked', String(item === chosen));
      });

      dl.setAttribute('href', chosen.getAttribute('data-url'));
      dlLabel.textContent = chosen.getAttribute('data-label');
      var icon = chosen.querySelector('svg');
      if (icon) dlIcon.innerHTML = icon.outerHTML;
      // install.sh covers macOS and Linux; the Windows installer does not use it.
      cmd.style.display = chosen.getAttribute('data-terminal') ? '' : 'none';
    }

    function isOpen() {
      return !menu.hidden;
    }
    function open() {
      menu.hidden = false;
      toggle.setAttribute('aria-expanded', 'true');
    }
    function close() {
      menu.hidden = true;
      toggle.setAttribute('aria-expanded', 'false');
    }

    toggle.addEventListener('click', function () {
      isOpen() ? close() : open();
    });
    // From the toggle, Down arrow opens the menu and steps into it, which is
    // what a menu button is expected to do.
    toggle.addEventListener('keydown', function (event) {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        open();
        var current = items.filter(function (item) {
          return item.getAttribute('aria-checked') === 'true';
        })[0] || items[0];
        current.focus();
      }
    });

    items.forEach(function (item, index) {
      item.addEventListener('click', function () {
        select(item.getAttribute('data-os'));
        close();
        toggle.focus();
      });
      item.addEventListener('keydown', function (event) {
        var step = event.key === 'ArrowDown' ? 1 : event.key === 'ArrowUp' ? -1 : 0;
        if (step) {
          event.preventDefault();
          items[(index + step + items.length) % items.length].focus();
        } else if (event.key === 'Escape') {
          close();
          toggle.focus();
        }
      });
    });

    // A click anywhere else, or a tab out of the control, closes the menu.
    document.addEventListener('click', function (event) {
      if (isOpen() && !split.contains(event.target)) close();
    });
    split.addEventListener('focusout', function (event) {
      if (isOpen() && !split.contains(event.relatedTarget)) close();
    });

    select(detect());
  }

  document.querySelectorAll('.copy').forEach(function (button) {
    button.addEventListener('click', function () {
      var source = document.getElementById(button.getAttribute('data-copy'));
      if (!source || !navigator.clipboard) return;
      navigator.clipboard.writeText(source.textContent.trim()).then(function () {
        var previous = button.textContent;
        button.textContent = 'Copied';
        setTimeout(function () {
          button.textContent = previous;
        }, 1600);
      });
    });
  });
})();
