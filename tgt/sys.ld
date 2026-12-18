/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/. */

ENTRY(mt_driver_entry)

PHDRS
{
	text	PT_LOAD FLAGS(5);
	rodata	PT_LOAD FLAGS(4);
	data	PT_LOAD FLAGS(6);
	dynamic	PT_DYNAMIC FLAGS(6);
	note	PT_NOTE FLAGS(4);
	stack	PT_GNU_STACK FLAGS(6);
}

SECTIONS
{
	. = SIZEOF_HEADERS;
	. = ALIGN(4096);
	.text : { *(.text .text.*) } :text

	. = ALIGN(4096);
	.rodata : { *(.rodata .rodata.*) } :rodata
	.mtdrv : { KEEP(*(.mtdrv)) } :rodata :note
	.dynsym : { *(.dynsym) } :rodata
	.dynstr : { *(.dynstr) } :rodata
	.hash : { *(.hash) } :rodata
	.gnu.hash : { *(.gnu.hash) } :rodata
	.rela.dyn : { *(.rela.*) } :rodata

	. = ALIGN(4096);
	.dynamic : { *(.dynamic) } :data :dynamic
	.got : { *(.got .got.*) } :data
	.data : { *(.data.rel.ro .data.rel.ro.*) *(.data .data.*) } :data
	.bss : { *(.bss .bss.*) *(COMMON) } :data

	/DISCARD/ : { *(.tdata*) *(.tbss*) *(.init_array*) *(.fini_array*) *(.interp) *(.comment) }
}
