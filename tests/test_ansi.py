import pytest

from janitor.site.ansi import ansi_to_html


@pytest.mark.parametrize(
    "line,html",
    [
        ("a <b> & c\n", "a &lt;b&gt; &amp; c"),
        (
            "\x1b[1;3;4mx\x1b[22;23;24my",
            '<span style="font-weight: bold; font-style: italic;'
            ' text-decoration: underline">x</span>y',
        ),
        (
            "\x1b[31;42mx\x1b[39;49my",
            '<span style="color: #cd0000; background-color: #00cd00">x</span>y',
        ),
        (
            "\x1b[91;101mx\x1b[my",
            '<span style="color: #ff0000; background-color: #ff0000">x</span>y',
        ),
        (
            "\x1b[38;5;3;48;5;12mx",
            '<span style="color: #cdcd00; background-color: #5c5cff">x</span>',
        ),
        (
            "\x1b[38;5;208;48;5;244mx",
            '<span style="color: #ff8700; background-color: #808080">x</span>',
        ),
        (
            "\x1b[1;38;2;255;165;0mx",
            '<span style="font-weight: bold; color: #ffa500">x</span>',
        ),
        ("\x1b[5mx", "x"),
        ("\x1b[38;5;256mx", "x"),
        ("\x1b[38;2;300;0;0mx", "x"),
        ("\x1b[38;9;31mx", "x"),
        ("\x1b[38:2::255:0:0mx", "x"),
        ("\x1b[1234mx", "x"),
        ("\x1b[2Kdone\x1b[?25l\x1b(B", "done"),
        ("\x1b]8;;https://example.com/\x07link\x1b]8;;\x1b\\", "link"),
    ],
)
def test_ansi_to_html(line, html):
    assert ansi_to_html([line]) == [html]


def test_ansi_to_html_carries_style_to_next_line():
    assert ansi_to_html(["\x1b[3;4mstart\n", "still\x1b[23;24m end\n"]) == [
        '<span style="font-style: italic; text-decoration: underline">start</span>',
        '<span style="font-style: italic; text-decoration: underline">still</span> end',
    ]
