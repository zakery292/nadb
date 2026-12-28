// The filter of a nadb check report. The report reads without it.
(function () {
  function start(root) {
    var form = root.querySelector('.filter');
    if (!form) return;
    var text = form.querySelector('#f-text'), file = form.querySelector('#f-file'), said = form.querySelector('#f-said');
    var parts = [].map.call(root.querySelectorAll('.part'), function (part) {
      return { e: part, causes: [].map.call(part.querySelectorAll('.cause'), function (c) {
        var places = [].map.call(c.querySelectorAll('.place'), function (p) { return { e: p, file: p.dataset.file, text: p.textContent.toLowerCase() }; });
        var about = c.querySelector('summary').textContent + ' ' + (c.querySelector('.instead') || { textContent: '' }).textContent;
        return { e: c, open: c.open, text: about.toLowerCase(), places: places };
      }) };
    });
    function filter() {
      var want = text.value.trim().toLowerCase(), of = file.value, all = 0, shown = 0;
      parts.forEach(function (part) {
        var any = false;
        part.causes.forEach(function (c) {
          var here = 0, whole = c.text.indexOf(want) >= 0;
          c.places.forEach(function (p) {
            var yes = (!of || p.file === of) && (whole || p.text.indexOf(want) >= 0);
            p.e.hidden = !yes;
            all++;
            if (yes) here++;
          });
          c.e.hidden = !here;
          c.e.open = want || of ? here > 0 : c.open;
          shown += here;
          any = any || here > 0;
        });
        part.e.hidden = !any;
      });
      said.textContent = want || of ? shown.toLocaleString('en-GB') + ' of ' + all.toLocaleString('en-GB') + ' shown' : '';
    }
    form.hidden = false;
    form.addEventListener('submit', function (e) { e.preventDefault(); });
    var wait;
    text.addEventListener('input', function () { clearTimeout(wait); wait = setTimeout(filter, 120); });
    file.addEventListener('change', filter);
  }
  window.nadbReport = start;
  start(document);
})();
