//! Messages of older versions that catalogues still have and that differ from
//! those of today only in their conversions, which the keys of catalogues do not
//! have. Upstream no longer finds them. `compat/check_translations.py` checks
//! that the list is complete.

pub(super) static OUTDATED: &[&[u8]] = &[
    b"\nWrite a message for tag:\n  %s\nLines starting with '%c' will be ignored.\n",
    b"\nWrite a message for tag:\n  %s\nLines starting with '%c' will be kept; you may remove them yourself if you want to.\n",
    b"---\nTo remove '%c' lines, make them ' ' lines (context).\nTo remove '%c' lines, delete them.\nLines starting with %c will be removed.\n",
    b"---\nTo remove '%s' lines, make them ' ' lines (context).\nTo remove '%s' lines, delete them.\nLines starting with %s will be removed.\n",
    b"Finding commits for commit graph in %d pack",
    b"Last command done (%d command done):",
    b"Lines starting with '%c' will be ignored, and an empty message aborts\nthe commit.\n",
    b"Next command to do (%d remaining command):",
    b"Please edit the description for the branch\n  %s\nLines starting with '%c' will be stripped.\n",
    b"Please enter the commit message for your changes. Lines starting\nwith '%c' will be ignored, and an empty message aborts the commit.\n",
    b"Please enter the commit message for your changes. Lines starting\nwith '%c' will be ignored.\n",
    b"Please enter the commit message for your changes. Lines starting\nwith '%c' will be kept; you may remove them yourself if you want to.\n",
    b"Please enter the commit message for your changes. Lines starting\nwith '%c' will be kept; you may remove them yourself if you want to.\nAn empty message aborts the commit.\n",
    b"The file '%s' contains a byte order mark (BOM). Please use UTF-%s as working-tree-encoding.",
    b"invalid value for %s: %s",
    b"unrecognized value for '%s': '%s'",
    b"write stream object %ld != %ju",
];
