class C
{
    void M()
    {
        switch (this)
        {
            case { P1: 1, P2: { P3: 3, P4: 4 } }:
                System.Console.Write(1);
                break;
        }
    }
}