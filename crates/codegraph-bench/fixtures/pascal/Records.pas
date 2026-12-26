unit Records;

interface

type
  TClient = class
  private
    fIn: record
      Headers: Pointer;
      URL, Method: string;
    end;
    fRows: array of packed record
      Id: Integer;
    end;
    fCount: Integer;
  public
    procedure Send;
  end;

  TCaches = array[1..4] of record
    Size: Integer;
  end;

  TState = record
    Seed: Integer;
    Data: record
      case Integer of
        0: (Lc: Pointer)
    end
  end;

var
  PosixInject: record
    GetSmbios: function(Index: Integer): string;
    OnIdle: procedure of object;
  end;
  Ready: Boolean;

const
  Origin: record X, Y: Integer; end = (X: 0; Y: 0);

implementation

procedure TClient.Send;
begin
  Post(fIn.URL);
end;

end.
