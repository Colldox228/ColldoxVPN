/* Nyqorix portal: small progressive enhancements. The site works without
 * JavaScript; this file only adds copy buttons, the QR show/hide toggle and
 * the custom top-up amount convenience. No inline scripts (CSP). */
(function () {
  'use strict';

  function flashLabel(btn, text) {
    var label = btn.querySelector('span') || btn;
    if (!btn.dataset.label) {
      btn.dataset.label = label.textContent;
    }
    label.textContent = text;
    btn.classList.add('is-done');
    window.clearTimeout(btn._nqTimer);
    btn._nqTimer = window.setTimeout(function () {
      label.textContent = btn.dataset.label;
      btn.classList.remove('is-done');
    }, 2000);
  }

  function fallbackCopy(el, text) {
    var ta = el;
    var temp = null;
    if (!('select' in el)) {
      temp = document.createElement('textarea');
      temp.value = text;
      temp.setAttribute('readonly', '');
      temp.className = 'sr-only';
      document.body.appendChild(temp);
      ta = temp;
    }
    ta.select();
    var ok = false;
    try {
      ok = document.execCommand('copy');
    } catch (e) {
      ok = false;
    }
    if (temp) {
      document.body.removeChild(temp);
    }
    return ok;
  }

  function copy(btn) {
    var target = document.querySelector(btn.getAttribute('data-copy'));
    if (!target) {
      return;
    }
    var text = 'value' in target ? target.value : target.textContent;
    text = text.trim();
    if (navigator.clipboard && window.isSecureContext) {
      navigator.clipboard.writeText(text).then(
        function () { flashLabel(btn, 'Скопировано'); },
        function () { flashLabel(btn, fallbackCopy(target, text) ? 'Скопировано' : 'Выделите и скопируйте'); }
      );
    } else {
      flashLabel(btn, fallbackCopy(target, text) ? 'Скопировано' : 'Выделите и скопируйте');
    }
  }

  function toggle(btn) {
    var target = document.querySelector(btn.getAttribute('data-toggle'));
    if (!target) {
      return;
    }
    var hidden = target.classList.toggle('is-hidden');
    btn.setAttribute('aria-expanded', hidden ? 'false' : 'true');
    var label = btn.querySelector('span');
    if (label) {
      label.textContent = hidden ? btn.getAttribute('data-label-show') : btn.getAttribute('data-label-hide');
    }
  }

  document.addEventListener('click', function (e) {
    var el = e.target.closest ? e.target.closest('[data-copy], [data-toggle]') : null;
    if (!el) {
      return;
    }
    if (el.hasAttribute('data-copy')) {
      e.preventDefault();
      copy(el);
    } else {
      e.preventDefault();
      toggle(el);
    }
  });

  // Read-only codes: select everything on focus for easy manual copying.
  document.addEventListener('focusin', function (e) {
    var t = e.target;
    if (t && t.classList && t.classList.contains('code') && t.readOnly) {
      t.select();
    }
  });

  // Top-up: typing a custom amount clears the preset choice and back.
  document.addEventListener('input', function (e) {
    var t = e.target;
    if (t && t.hasAttribute && t.hasAttribute('data-custom-amount') && t.value.trim() !== '') {
      var radios = document.querySelectorAll('input[name="amount"]');
      for (var i = 0; i < radios.length; i++) {
        radios[i].checked = false;
      }
    }
  });
  document.addEventListener('change', function (e) {
    var t = e.target;
    if (t && t.name === 'amount' && t.checked) {
      var custom = document.querySelector('[data-custom-amount]');
      if (custom) {
        custom.value = '';
      }
    }
  });
})();
