"""Generated ordinary TeX/PNG fixtures shared by runtime checks."""

import struct
import zlib


def png(path, number):
    def chunk(kind, payload):
        return struct.pack('>I', len(payload)) + kind + payload + struct.pack('>I', zlib.crc32(kind + payload))
    pixel = bytes([number * 7 % 256, number * 13 % 256, 90, 128])
    rows = (b'\0' + pixel * 1024) * 1024
    path.write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 1024, 1024, 8, 6, 0, 0, 0))
                     + chunk(b'IDAT', zlib.compress(rows)) + chunk(b'IEND', b''))


def document(project, source=None):
    project.mkdir(parents=True, exist_ok=True)
    (project / 'main.tex').write_text(source or '\\documentclass{article}\n\\begin{document}Probe.\\end{document}\n', encoding='utf-8')


def pad(project, count):
    for n in range(count):
        path = project / f'unused-tree/bucket{n // 100}/group{n // 10}/leaf{n}'
        path.mkdir(parents=True, exist_ok=True)
        (path / 'unused.dat').touch()


def dependency_document(project, count=1024):
    """Fixed ordinary referenced inputs, rather than unused traversal padding."""
    document(project)
    inputs = []
    for number in range(count):
        relative = f'dependencies/bucket{number // 32:03d}/input{number:04d}.tex'
        path = project / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f'% Ordinary referenced dependency {number}.\n', encoding='utf-8')
        inputs.append(path)
    body = '\n'.join('\\input{' + path.relative_to(project).as_posix() + '}' for path in inputs)
    document(project, '\\documentclass{article}\n\\begin{document}\n' + body + '\nProbe.\\end{document}\n')
    return inputs


MATH_HEADER = r"""\documentclass[10pt]{article}
\usepackage{amsmath,amssymb}
\setlength{\textheight}{620pt}
\setlength{\textwidth}{380pt}
\setlength{\oddsidemargin}{42pt}
\setlength{\topmargin}{-25pt}
\begin{document}
"""
MATH_PAGE = r"""\section*{Estimation from sample @P@}
\noindent\textbf{Experiment @N@.}
A sensor records \(n=@M@\) readings of a signal with unknown mean
\(\mu\) and finite variance \(\sigma^2\). We use the first batch to estimate
the location and reserve the rest for an independent check. In this trial
the baseline is \(b=@B@\). Subtracting a constant before accumulation keeps
the partial sums small without changing the spread of the data. Define
\[
  \bar x_n=b+\frac{1}{n}\sum_{i=1}^{n}(x_i-b),\qquad
  s_n^2=\frac{1}{n-1}\sum_{i=1}^{n}(x_i-\bar x_n)^2 .
\]
For independent observations with the same distribution, the variance of
the sample mean is \(\sigma^2/n\). The uncertainty of an individual reading
can be much larger. To see how the distinction affects a decision, choose
a tolerance \(t>0\) and apply the second moment bound to the centered mean.
\begin{align*}
  \mathbb{E}[(\bar x_n-\mu)^2]
  &= \frac{1}{n^2}\sum_{i=1}^n\mathbb{E}[(x_i-\mu)^2]
   = \frac{\sigma^2}{n},\\
  \Pr\!\left(\left|\bar x_n-\mu\right|\ge t\right)
  &\le \frac{\sigma^2}{n t^2}.
\end{align*}
\textit{A second batch.}
Suppose that another \(m=@K@\) readings arrive and that their mean is
\(\bar y_m\). Adding the two means with equal weights would give a small
batch the same influence as a large one. Instead we keep the two sample
counts and combine the estimates in proportion to the information available.
For the pooled mean and its standard error under the same assumptions we obtain
\[
  \hat\mu=\bar x_n+\frac{m}{n+m}(\bar y_m-\bar x_n),
  \qquad \operatorname{SE}(\hat\mu)=\frac{\sigma}{\sqrt{n+m}}.
\]
\textbf{Interpretation.}
If nearby observations share a common disturbance, successive errors can
move in the same direction. The cross terms then contribute to the variance
of the average. Compare the pooled estimate with a separate set of readings
from another instrument before using the nominal uncertainty. A plot of
residuals in acquisition order can reveal a slow drift that a histogram
would hide. Record the batch size and the calibration date with each estimate.
"""

MATH_END = "\\end{document}\n"

def math_document(edit, pages=50):
    """Vary text and inline math on the middle page. Keep every edit the same size."""
    body = []
    for page in range(1, pages + 1):
        active = page == (pages + 1) // 2
        serial = 70000 + edit if active else 10000 + page
        count = 800 + edit if active else 120 + 13 * page
        body.append(MATH_PAGE.replace('@P@', str(page)).replace('@N@', str(serial))
                    .replace('@M@', str(count)).replace('@K@', str(50 + 7 * page))
                    .replace('@B@', str(10 + page)))
    return MATH_HEADER + '\\newpage\n'.join(body) + MATH_END


def math_text_matches(text, edit, pages=50):
    """Reject missing, stale and reordered pages, including an unchanged formula."""
    sections = text.split('\f')
    if len(sections) != pages + 1 or sections[-1].strip():
        return False
    for page, section in enumerate(sections[:-1], 1):
        compact = ''.join(section.split())
        active = page == (pages + 1) // 2
        serial = 70000 + edit if active else 10000 + page
        count = 800 + edit if active else 120 + 13 * page
        if not compact.startswith(f'Estimationfromsample{page}Experiment{serial}.'):
            return False
        if f'recordsn={count}readings' not in compact or 'witheachestimate.' not in compact:
            return False
    return True
