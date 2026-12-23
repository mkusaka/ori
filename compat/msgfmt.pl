#!/usr/bin/perl
# Compiles a catalogue of translations, like msgfmt(1):
#   perl compat/msgfmt.pl <file.po> <file.mo>
# Fuzzy, obsolete and empty translations are left out. The hash table, which is
# optional in the format, is not written.
use strict;
use warnings;

my ($po, $mo) = @ARGV;
die "usage: msgfmt.pl <file.po> <file.mo>\n" unless @ARGV == 2;
open(my $in, '<:raw', $po) or die "$po: $!\n";

my %escape = (n => "\n", t => "\t", r => "\r", a => "\a", b => "\b", f => "\f", v => "\013");
my (%messages, %entry, $field, $fuzzy);

sub finish {
	my %e = %entry;
	my $skip = $fuzzy;
	(%entry, $field, $fuzzy) = ();
	return unless defined $e{msgid};
	my $id = $e{msgid};
	my $str = $e{'msgstr'} // $e{'msgstr[0]'};
	die "$po:$.: no translation for '$id'\n" unless defined $str;
	# msgfmt keeps the header even if it is marked as fuzzy.
	return if $id ne '' && ($skip || $str eq '');
	# msgfmt drops the time, so that equal translations give equal files.
	$str =~ s/^POT-Creation-Date:.*\n//m if $id eq '';
	if (defined $e{msgid_plural}) {
		$id .= "\0$e{msgid_plural}";
		for (my $i = 1; defined $e{"msgstr[$i]"}; $i++) {
			$str .= "\0" . $e{"msgstr[$i]"};
		}
	}
	$id = "$e{msgctxt}\004$id" if defined $e{msgctxt};
	die "$po:$.: '$id' occurs twice\n" if exists $messages{$id};
	$messages{$id} = $str;
}

while (my $line = <$in>) {
	$line =~ s/[\r\n]+\z//;
	if ($line =~ /^#,.*\bfuzzy\b/) {
		finish() if defined $entry{msgid};
		$fuzzy = 1;
	} elsif ($line =~ /^\s*(?:#|\z)/) {
		finish() if defined $entry{msgid};
	} elsif ($line =~ /^\s*(msgctxt|msgid|msgid_plural|msgstr(?:\[\d+\])?)?\s*"((?:[^"\\]|\\.)*)"\s*\z/) {
		my ($name, $text) = ($1, $2);
		if (defined $name) {
			finish() if $name =~ /^(?:msgctxt|msgid)\z/ && defined $entry{msgid};
			die "$po:$.: a second $name\n" if defined $entry{$name};
			$field = $name;
			$entry{$field} = '';
		}
		die "$po:$.: text without a keyword\n" unless defined $field;
		$text =~ s{\\(?:([0-7]{1,3})|x([0-9a-fA-F]{1,2})|(.))}
		          {defined $1 ? chr(oct $1) : defined $2 ? chr(hex $2) : $escape{$3} // $3}ge;
		$entry{$field} .= $text;
	} else {
		die "$po:$.: syntax error\n";
	}
}
finish();
close($in) or die "$po: $!\n";

# Macros of <inttypes.h> are written as "%<PRIuMAX>". "j" stands for intmax_t in
# C99, whatever the system. An int has 32 bits everywhere. Upstream's PRItime is
# for an unsigned type.
sub portable {
	my ($text) = @_;
	$text =~ s/%([-+ #0'\d.*\$]*)<PRI(?:time|([diouxX])(\w+))>/"%$1" . (($3 || '') eq '32' ? '' : 'j') . ($2 || 'u')/ge;
	return $text;
}
%messages = map { portable($_) => portable($messages{$_}) } keys %messages;

# The header, the tables of the msgids and of the translations, the strings.
my @ids = sort keys %messages;
my $at = 28 + 16 * @ids;
my ($tables, $strings) = ('', '');
for my $text (@ids, @messages{@ids}) {
	$tables .= pack('VV', length $text, $at + length $strings);
	$strings .= "$text\0";
}
my $header = pack('V7', 0x950412de, 0, scalar @ids, 28, 28 + 8 * @ids, 0, $at);
open(my $out, '>:raw', $mo) or die "$mo: $!\n";
print $out $header, $tables, $strings or die "$mo: $!\n";
close($out) or die "$mo: $!\n";
