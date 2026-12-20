/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/. */

ENTRY(_start)

PHDRS
{
	rodata	PT_LOAD FILEHDR PHDRS FLAGS(4);
	text	PT_LOAD FLAGS(5);
	data	PT_LOAD FLAGS(6);
	dynamic	PT_DYNAMIC FLAGS(6);
	note	PT_NOTE FLAGS(4);
	tls	PT_TLS FLAGS(4);
	relro	PT_GNU_RELRO FLAGS(4);
	stack	PT_GNU_STACK FLAGS(6);
}

SECTIONS
{
	/* The headers are mapped with rodata: mtos.dll's loader finds the
	   phdrs and PT_DYNAMIC of an image the kernel mapped at its vaddr 0. */
	. = SIZEOF_HEADERS;
	.rodata : { *(.rodata .rodata.*) } :rodata
	/* Named, or the linker would put them after .mtnote and in PT_NOTE. */
	.eh_frame_hdr : { *(.eh_frame_hdr) } :rodata
	.eh_frame : { KEEP(*(.eh_frame)) } :rodata
	.mtnote : { KEEP(*(.mtnote)) } :rodata :note
	.dynsym : { *(.dynsym) } :rodata
	.dynstr : { *(.dynstr) } :rodata
	.hash : { *(.hash) } :rodata
	.gnu.hash : { *(.gnu.hash) } :rodata
	.rela.dyn : { *(.rela.*) } :rodata

	. = ALIGN(4096);
	.text : { *(.text .text.*) } :text

	. = ALIGN(4096);
	.tdata : { *(.tdata .tdata.*) } :data :tls
	.tbss : { *(.tbss .tbss.*) } :data :tls
	.init_array : { KEEP(*(SORT_BY_INIT_PRIORITY(.init_array.*))) KEEP(*(.init_array)) } :data :relro
	.fini_array : { KEEP(*(SORT_BY_INIT_PRIORITY(.fini_array.*))) KEEP(*(.fini_array)) } :data :relro
	.data.rel.ro : { *(.data.rel.ro .data.rel.ro.*) } :data :relro
	.dynamic : { *(.dynamic) } :data :relro :dynamic
	/* Padded so PT_GNU_RELRO ends on a page: the loader protects whole
	   pages only. */
	.got : { *(.got .got.*) . = ALIGN(4096); } :data :relro
	. = ALIGN(4096);
	.data : { *(.data .data.*) } :data
	.bss : { *(.bss .bss.*) *(COMMON) } :data

	/DISCARD/ : { *(.interp) *(.comment) }
}
