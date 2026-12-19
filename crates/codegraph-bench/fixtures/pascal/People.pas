unit People;

interface

type
  TRec = record
    A: Integer;
    class operator Implicit(const [ref] Src: TRec): Integer;
    procedure CopyFrom([ref] const Source: TRec);
    procedure AfterRec;
  end;

  TPeopleController = class(TMVCController)
  public
    [MVCPath('/people')]
    [MVCHTTPMethod([httpPOST])]
    function CreatePerson([MVCFromBody] const Person: TPerson): IMVCResponse;
    function Search(const [MVCFromQueryString('q', '')] Query: string;
      [MVCFromHeader('X-Page')] [MVCInject] Page: Integer;
      const [MVCFromQueryString('order',
        'name')] Order: string): IMVCResponse;
    function Find<T>(const [ref] Key: TKey): T;
    procedure Last;
  end;

implementation

end.
