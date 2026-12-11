# What this repository adds to the formatting devshell gives every project
# (mdformat, nixfmt, shfmt for .envrc, taplo).
{
  programs = {
    # The README's footnote, which mdformat would escape without it
    mdformat.plugins = ps: [ ps.mdformat-footnote ];
    rustfmt.enable = true;
  };
}
