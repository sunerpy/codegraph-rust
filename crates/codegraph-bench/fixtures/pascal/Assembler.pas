unit Assembler;

interface

function Log2Of(const V: Double): Double;
function DivMod10(var Dividend: Cardinal): Cardinal;
procedure Fill(P: Pointer);
procedure After;

implementation

procedure Fill(P: Pointer);
{$IFDEF FPC}nostackframe; assembler; asm {$ELSE} asm .noframe {$ENDIF}
  mov eax, 1
end;

function Log2Of(const V: Double): Double;
{$IFDEF WIN32_ASM}
asm
  fld1
  fld V
  fyl2x
{$ELSE}
begin
  Result := Log2(V);
{$ENDIF}
end;

function DivMod10(var Dividend: Cardinal): Cardinal;
{$IFNDEF WIN32_ASM}
var
  Divided: Cardinal;
begin
  Divided := Dividend div 10;
  Result := Remainder(Dividend, Divided);
{$ELSE}
const
  C10: Cardinal = 10;
asm
  mov ecx, eax
  div C10
{$ENDIF}
end;

procedure After;
begin
  Finish(1);
end;

end.
