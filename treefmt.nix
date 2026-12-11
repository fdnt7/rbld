# What this repository adds to the formatting devshell gives every project
# (mdformat, nixfmt, shfmt for .envrc, taplo).
{
  programs = {
    # The README's footnote and tables, which mdformat would escape or
    # flatten without them
    mdformat.plugins = ps: [
      ps.mdformat-footnote
      ps.mdformat-gfm
    ];
    rustfmt.enable = true;
  };
}
