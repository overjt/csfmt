using System;

class C
{
    void M()
    {
        switch (0)
        {
            case 0:
                {
                    using (var a = b)
                    {
                    }
                    break;
                }
        }
    }
}