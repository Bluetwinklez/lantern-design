---
title: Can Lantern Design open InDesign files?
description: Lantern Design opens and exports InDesign Markup (.idml) files. The Open dialog does not list InDesign's own .indd format.
order: 30
verified: 0.7.1
---

Yes for IDML, the InDesign Markup format. Lantern Design can open `.idml` files and export them with **File**, then **Export IDML…**.

The **Open…** dialog lists `.designcraft` and `.idml` files only, so it does not offer InDesign's own `.indd` files. See [Open a Lantern Design or InDesign (IDML) file](../guides/open-a-file.md).

IDML import is not complete. Open issues in the tracker report that custom text-wrap boundaries ([#451](upstream issue 451)) and saved image clipping paths ([#450](upstream issue 450)) are lost when importing IDML, and that bullets and numbers in lists show as missing-font magenta in some templates ([#110](upstream issue 110)). Check your layout after importing.

Lantern Design can also export PDF (including PDF/X-4 and PDF/A-2b), PNG and EPUB. See [Export a PDF](../guides/export-a-pdf.md).
